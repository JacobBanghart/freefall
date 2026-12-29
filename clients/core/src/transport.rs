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
use std::time::{Duration, Instant};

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

/// A write that moves nothing for this long means the link is dead. Without a
/// limit the session hangs in it for minutes, deaf to Stop too: a phone in a
/// car lost its network and only heard of it 155 s later
/// (clients/android/TICKETS.md #24). Longer than the 20 s a moving car's link
/// freezes for and then goes on (PING_TIMEOUT_S in server/__init__.py).
const SEND_STALLED: Duration = Duration::from_secs(30);
/// How long one try to write waits: a try cut short by a frozen app counts as
/// one, however long the freeze.
const SEND_TRY: Duration = Duration::from_secs(1);
/// Nothing heard for this long, not even the answer to a ping: the link is
/// dead, though nothing was sent that would show it. As long as the brain
/// waits for this side (PING_TIMEOUT_S).
const SILENT: Duration = Duration::from_secs(60);
/// Quiet for this long, and the brain is pinged. It pings every 20 s itself,
/// but a new connection can die before its first.
const PING_AFTER: Duration = Duration::from_secs(25);

pub struct WsTransport {
    ws: WebSocket<TcpStream>,
    silence: Silence,
    /// [`SEND_STALLED`].
    send_limit: Duration,
}

/// How long the brain has been silent while this app was listening.
struct Silence {
    limit: Duration,
    /// Asked for a sign of life since the last thing heard.
    pinged: bool,
    quiet: Duration,
    last: Instant,
}

impl Silence {
    fn new(limit: Duration) -> Self {
        Silence {
            limit,
            pinged: false,
            quiet: Duration::ZERO,
            last: Instant::now(),
        }
    }
    fn heard(&mut self) {
        self.pinged = false;
        self.quiet = Duration::ZERO;
        self.last = Instant::now();
    }
    /// A read found nothing. A gap between reads counts as a second at most,
    /// since a frozen app wasn't listening.
    fn nothing(&mut self) -> Quiet {
        self.quiet += self.last.elapsed().min(Duration::from_secs(1));
        self.last = Instant::now();
        if self.pinged && self.quiet >= self.limit {
            Quiet::TooLong
        } else if !self.pinged && self.quiet >= PING_AFTER.min(self.limit / 2) {
            self.pinged = true;
            Quiet::Ping
        } else {
            Quiet::Fine
        }
    }
}

#[derive(Debug, PartialEq)]
enum Quiet {
    Fine,
    Ping,
    TooLong,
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
        stream.set_write_timeout(Some(SEND_TRY)).map_err(|e| e.to_string())?;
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
        Ok(WsTransport {
            ws,
            silence: Silence::new(SILENT),
            send_limit: SEND_STALLED,
        })
    }

    /// Give up after this long: on a send that moves nothing, and on a silent
    /// brain (tests).
    #[doc(hidden)]
    pub fn set_limits(&mut self, limit: Duration) {
        self.send_limit = limit;
        self.silence.limit = limit;
    }

    fn send(&mut self, m: Message) -> Result<(), String> {
        let mut sent = self.ws.send(m);
        let mut stalled = Duration::ZERO;
        // Cut short, not lost: the rest of the message waits in the buffer.
        while let Err(tungstenite::Error::Io(e)) = &sent {
            if !nothing_read(e) {
                break;
            }
            if e.kind() != ErrorKind::Interrupted {
                stalled += SEND_TRY;
                if stalled >= self.send_limit {
                    return Err(format!("nothing gets through to the brain ({} s)", stalled.as_secs()));
                }
            }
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
            let read = self.ws.read();
            if read.is_ok() {
                self.silence.heard();
            }
            return match read {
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
                Err(tungstenite::Error::Io(e)) if nothing_read(&e) => {
                    match self.silence.nothing() {
                        Quiet::Fine => {}
                        Quiet::Ping => self.send(Message::Ping(Vec::new().into()))?,
                        Quiet::TooLong => {
                            return Err(format!(
                                "nothing heard from the brain for {} s",
                                self.silence.limit.as_secs()
                            ));
                        }
                    }
                    Ok(None)
                }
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
    fn a_silent_brain_is_pinged_then_given_up_and_a_freeze_is_not_silence() {
        let ago = |ms| Instant::now() - Duration::from_millis(ms);
        let mut s = Silence::new(Duration::from_millis(2500));
        // A frozen app: one long gap is a second at most.
        s.last = ago(90_000);
        assert_eq!(s.nothing(), Quiet::Fine);
        s.last = ago(600);
        assert_eq!(s.nothing(), Quiet::Ping);
        s.last = ago(100);
        assert_eq!(s.nothing(), Quiet::Fine); // time to answer
        s.last = ago(900);
        assert_eq!(s.nothing(), Quiet::TooLong);
        s.heard();
        assert_eq!(s.nothing(), Quiet::Fine);
    }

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
