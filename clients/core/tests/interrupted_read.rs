//! A read cut short by the system is not a lost connection. Android freezes
//! and thaws a phone app behind the lock screen; a socket read with a timeout
//! then fails with EINTR, which dropped and reopened the session every few
//! seconds (clients/android/TICKETS.md #23). Stopping and continuing this
//! process does the same to the read. Its own file: the stop is process-wide.
#![cfg(target_os = "linux")]

use std::net::TcpListener;
use std::process::Command;
use std::time::Duration;

use freefall_client_core::transport::{Incoming, Transport, WsTransport};

#[test]
fn a_read_interrupted_by_a_stop_and_continue_keeps_the_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        ws.send(tungstenite::Message::text("still here")).unwrap();
        let _ = ws.read(); // until the client goes
    });
    let mut t = connect(&url);
    let pid = std::process::id();
    let mut kill = Command::new("sh")
        .args([
            "-c",
            &format!("for i in 1 2 3; do sleep 0.2; kill -STOP {pid}; sleep 0.1; kill -CONT {pid}; done"),
        ])
        .spawn()
        .unwrap();
    let mut got = None;
    for _ in 0..5 {
        if let Some(m) = t.recv(Duration::from_secs(2)).expect("the connection stays up") {
            got = Some(m);
            break;
        }
    }
    kill.wait().unwrap();
    assert!(matches!(got, Some(Incoming::Text(s)) if s == "still here"));
    drop(t);
    server.join().unwrap();
}

fn connect(url: &str) -> impl Transport {
    WsTransport::connect(url, Duration::from_secs(2)).unwrap()
}
