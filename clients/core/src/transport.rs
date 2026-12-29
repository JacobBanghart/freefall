//! The WebSocket to the brain, and an in-memory pair for tests.
//!
//! Plain `ws://` to a brain on this machine (127.0.0.1, ::1 or localhost),
//! or, with a session token, at a Tailscale address: the tailnet's WireGuard
//! encrypts the link, and the brain asks for the token in the handshake
//! (`freefall serve --token-file`). Never a brain on Wi-Fi, a LAN or the
//! internet.

use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::{Message, WebSocket};

use crate::protocol::SESSION_PATH;

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Text(String),
    Binary(Vec<u8>),
    Closed,
}

pub trait Transport {
    fn send_text(&mut self, text: String) -> Result<(), String>;
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String>;
    /// None when nothing arrived within `timeout`.
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String>;
}

/// Parse `ws://HOST:PORT/v1/session` and refuse anything that is not loopback.
pub fn loopback_addr(url: &str) -> Result<SocketAddr, String> {
    brain_addr(url, false)
}

/// A Tailscale address: 100.64.0.0/10 or fd7a:115c:a1e0::/48.
pub fn is_tailnet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.octets()[0] == 100 && a.octets()[1] & 0xc0 == 64,
        IpAddr::V6(a) => a.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// Parse `ws://HOST:PORT/v1/session`: loopback, or a Tailscale address when
/// the session carries a token (`tailnet`).
pub fn brain_addr(url: &str, tailnet: bool) -> Result<SocketAddr, String> {
    let rest = url
        .strip_prefix("ws://")
        .ok_or("only ws:// to a local brain is supported")?;
    let (authority, path) = rest
        .split_once('/')
        .map(|(a, p)| (a, format!("/{p}")))
        .unwrap_or((rest, String::new()));
    if path != SESSION_PATH {
        return Err(format!("brain URL must end in {SESSION_PATH}"));
    }
    if authority.contains('@') {
        return Err("no credentials in the brain URL".into());
    }
    let addrs: Vec<SocketAddr> = authority
        .to_socket_addrs()
        .map_err(|e| format!("bad brain address: {e}"))?
        .collect();
    let addr = addrs.first().copied().ok_or("bad brain address")?;
    if addrs.iter().all(|a| a.ip().is_loopback()) {
        return Ok(addr);
    }
    if !tailnet {
        return Err(
            "the brain must be on this machine (loopback), or at a Tailscale address with a session token".into(),
        );
    }
    if !addrs.iter().all(|a| is_tailnet(a.ip())) {
        return Err(
            "a brain off this machine must be at a Tailscale address (100.64.0.0/10), never on Wi-Fi or a LAN".into(),
        );
    }
    Ok(addr)
}

/// Nothing was read in time, or the system cut the read short: Android
/// freezes and thaws an app behind the lock screen, and a read with a timeout
/// then ends in EINTR. The connection is fine either way.
pub fn nothing_read(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
    )
}

pub struct WsTransport {
    ws: WebSocket<TcpStream>,
}

impl WsTransport {
    pub fn connect(url: &str, timeout: Duration) -> Result<Self, String> {
        Self::connect_with_token(url, None, timeout)
    }

    /// With a session token the brain may also be at a Tailscale address;
    /// the token goes in the handshake as `Authorization: Bearer`.
    pub fn connect_with_token(url: &str, token: Option<&str>, timeout: Duration) -> Result<Self, String> {
        use tungstenite::client::IntoClientRequest;
        let token = token.map(str::trim).filter(|t| !t.is_empty());
        if let Some(t) = token {
            if !t.chars().all(|c| c.is_ascii_graphic()) {
                return Err("the session token is one line of visible ASCII".into());
            }
        }
        let addr = brain_addr(url, token.is_some())?;
        let stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("cannot reach the brain: {e}"))?;
        stream.set_nodelay(true).ok();
        stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        let mut request = url.into_client_request().map_err(|e| format!("bad brain URL: {e}"))?;
        if let Some(t) = token {
            let value = format!("Bearer {t}").parse().map_err(|_| "bad session token")?;
            request.headers_mut().insert("Authorization", value);
        }
        let (ws, _resp) = tungstenite::client::client(request, stream).map_err(|e| match e {
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r)) if r.status() == 401 => {
                "the brain refused the session token".to_string()
            }
            e => format!("handshake failed: {e}"),
        })?;
        Ok(WsTransport { ws })
    }

    fn send(&mut self, m: Message) -> Result<(), String> {
        let mut sent = self.ws.send(m);
        // Cut short, not lost: the rest of the message waits in the buffer.
        while matches!(&sent, Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::Interrupted) {
            sent = self.ws.flush();
        }
        sent.map_err(|e| e.to_string())
    }
}

impl Transport for WsTransport {
    fn send_text(&mut self, text: String) -> Result<(), String> {
        self.send(Message::text(text))
    }
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        self.send(Message::binary(bytes))
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
        self.ws
            .get_mut()
            .set_read_timeout(Some(timeout.max(Duration::from_millis(1))))
            .map_err(|e| e.to_string())?;
        loop {
            return match self.ws.read() {
                Ok(Message::Text(t)) => Ok(Some(Incoming::Text(t.as_str().to_string()))),
                Ok(Message::Binary(b)) => Ok(Some(Incoming::Binary(b.to_vec()))),
                // Why it closed goes in the log: "brain closed the session"
                // alone hid a keepalive the brain gave up on.
                Ok(Message::Close(Some(f))) if f.code != CloseCode::Normal => Err(format!(
                    "brain closed the session ({} {})",
                    u16::from(f.code),
                    f.reason.as_str()
                )),
                Ok(Message::Close(_)) => Ok(Some(Incoming::Closed)),
                Ok(_) => continue, // ping/pong: tungstenite answers on the next write
                Err(tungstenite::Error::Io(e)) if nothing_read(&e) => Ok(None),
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    Ok(Some(Incoming::Closed))
                }
                Err(e) => Err(e.to_string()),
            };
        }
    }
}

/// One end of an in-memory connection.
pub struct MemTransport {
    tx: Sender<Incoming>,
    rx: Receiver<Incoming>,
}

/// (client end, brain end).
pub fn mem_pair() -> (MemTransport, MemTransport) {
    let (a_tx, a_rx) = channel();
    let (b_tx, b_rx) = channel();
    (MemTransport { tx: a_tx, rx: b_rx }, MemTransport { tx: b_tx, rx: a_rx })
}

impl Transport for MemTransport {
    fn send_text(&mut self, text: String) -> Result<(), String> {
        self.tx.send(Incoming::Text(text)).map_err(|_| "peer gone".into())
    }
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        self.tx.send(Incoming::Binary(bytes)).map_err(|_| "peer gone".into())
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(m) => Ok(Some(m)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Ok(Some(Incoming::Closed)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_brains() {
        assert!(loopback_addr("ws://127.0.0.1:8765/v1/session").is_ok());
        assert!(loopback_addr("ws://[::1]:8765/v1/session").is_ok());
        assert!(loopback_addr("ws://10.0.0.2:8765/v1/session").is_err());
        assert!(loopback_addr("ws://8.8.8.8:80/v1/session").is_err());
        assert!(loopback_addr("wss://127.0.0.1:8765/v1/session").is_err());
        assert!(loopback_addr("ws://127.0.0.1:8765/other").is_err());
        let with_credentials = format!("ws://user{}127.0.0.1:8765/v1/session", '@');
        assert!(loopback_addr(&with_credentials).is_err());
    }

    #[test]
    fn a_tailnet_brain_needs_a_token_and_nothing_else_is_remote() {
        let tailnet = "ws://100.64.0.1:8765/v1/session";
        assert!(brain_addr(tailnet, false).is_err());
        assert!(brain_addr(tailnet, true).is_ok());
        assert!(brain_addr("ws://[fd7a:115c:a1e0::5]:8765/v1/session", true).is_ok());
        assert!(brain_addr("ws://127.0.0.1:8765/v1/session", true).is_ok());
        for lan in ["10.0.0.2", "192.168.1.20", "100.128.0.1", "8.8.8.8"] {
            assert!(
                brain_addr(&format!("ws://{lan}:8765/v1/session"), true).is_err(),
                "{lan}"
            );
        }
        assert!(is_tailnet("100.127.255.255".parse().unwrap()));
        assert!(!is_tailnet("100.63.0.1".parse().unwrap()));
    }
}
