//! The brain on the phone's Live socket: a WebSocket over TLS (rustls with
//! Mozilla's roots) to Gemini Live, for freefall-phone-brain's `live`. The
//! key (freefall.json `gemini_key`) goes in the `x-goog-api-key` header and
//! nowhere else: never logged, never in an error.

use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use freefall_phone_brain::live::{LiveConnect, LiveSocket};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Gemini {
    key: String,
}

impl Gemini {
    pub fn new(key: String) -> Gemini {
        Gemini { key }
    }

    /// `text` with the key taken out, for an error line.
    fn clean(&self, text: impl std::fmt::Display) -> String {
        text.to_string().replace(&self.key, "[key]")
    }
}

impl std::fmt::Debug for Gemini {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Gemini { key: [hidden] }")
    }
}

type Tls = StreamOwned<ClientConnection, TcpStream>;

impl LiveConnect for Gemini {
    fn connect(&self, url: &str) -> Result<Box<dyn LiveSocket>, String> {
        let mut request = url.into_client_request().map_err(|e| self.clean(e))?;
        let key = self.key.parse().map_err(|_| "the Gemini key is not a valid header value".to_string())?;
        request.headers_mut().insert("x-goog-api-key", key);
        let host = request.uri().host().ok_or("a Live URL without a host")?.to_string();
        let port = request.uri().port_u16().unwrap_or(443);
        let addr = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|e| format!("Gemini Live: {host}: {e}"))?
            .next()
            .ok_or_else(|| format!("Gemini Live: {host} has no address"))?;
        let tcp = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| format!("Gemini Live: {e}"))?;
        let _ = tcp.set_nodelay(true);
        tcp.set_read_timeout(Some(CONNECT_TIMEOUT)).map_err(|e| e.to_string())?;
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        // ring, as ferrotwin-http's Rust client: aws-lc-rs would need cmake and NASM for Android.
        #[allow(deprecated)] // rustls would rather have a post-quantum provider
        let provider = rustls::crypto::ring::default_provider();
        let config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = ServerName::try_from(host.clone()).map_err(|_| format!("Gemini Live: not a host name: {host}"))?;
        let tls = ClientConnection::new(Arc::new(config), name).map_err(|e| format!("Gemini Live TLS: {e}"))?;
        let (ws, _) = tungstenite::client(request, StreamOwned::new(tls, tcp))
            .map_err(|e| format!("Gemini Live: {}", self.clean(e)))?;
        Ok(Box::new(Socket {
            ws,
            key: self.key.clone(),
        }))
    }
}

struct Socket {
    ws: WebSocket<Tls>,
    key: String,
}

impl Socket {
    fn clean(&self, text: impl std::fmt::Display) -> String {
        text.to_string().replace(&self.key, "[key]")
    }
}

impl LiveSocket for Socket {
    fn send(&mut self, text: &str) -> Result<(), String> {
        self.ws
            .send(Message::text(text))
            .map_err(|e| format!("Gemini Live: {}", self.clean(e)))
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<String>, String> {
        let timeout = timeout.max(Duration::from_millis(1));
        self.ws
            .get_mut()
            .sock
            .set_read_timeout(Some(timeout))
            .map_err(|e| e.to_string())?;
        match self.ws.read() {
            Ok(Message::Text(t)) => Ok(Some(t.to_string())),
            // Gemini sends its JSON in binary frames too.
            Ok(Message::Binary(b)) => Ok(Some(String::from_utf8_lossy(&b).into_owned())),
            Ok(Message::Close(frame)) => {
                let why = frame.map(|f| format!("{} {}", u16::from(f.code), f.reason)).unwrap_or_default();
                Err(format!("Gemini Live closed the socket ({})", self.clean(why.trim())))
            }
            Ok(_) => Ok(None), // ping, pong: tungstenite answers them
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(None),
            Err(e) => Err(format!("Gemini Live: {}", self.clean(e))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_listening_fails_without_the_key() {
        // A port that was free a moment ago.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let g = Gemini::new("AIza-test-secret".into());
        let err = g.connect(&format!("wss://127.0.0.1:{port}/ws")).err().unwrap();
        assert!(err.starts_with("Gemini Live"), "{err}");
        assert!(!err.contains("AIza") && !format!("{g:?}").contains("AIza"));
    }

    /// Reaches Google (free: the key is not one): TLS and the WebSocket
    /// work, and the refusal comes back without the key.
    /// `cargo test -- --ignored a_bad_key`
    #[test]
    #[ignore]
    fn a_bad_key_is_refused_by_gemini_live() {
        let g = Gemini::new("not-a-real-key".into());
        let result = g.connect(freefall_phone_brain::live::URL).and_then(|mut s| {
            s.send(&freefall_phone_brain::live::setup(&[]).to_string())?;
            for _ in 0..100 {
                if let Some(m) = s.recv(Duration::from_millis(100))? {
                    return Ok(m);
                }
            }
            Err("no answer".into())
        });
        let err = result.expect_err("a bad key is refused");
        eprintln!("{err}");
        assert!(err.starts_with("Gemini Live"), "{err}");
        assert!(!err.contains("not-a-real-key"), "{err}");
    }
}
