//! A brain that stops reading (a dead link) ends the send within seconds, so
//! the session can reconnect and Stop still works (clients/android/TICKETS.md #24).

use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use freefall_client_core::transport::{Incoming, Transport, WsTransport};

#[test]
fn a_send_into_a_dead_link_fails_soon() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let (done, wait) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        let _ = wait.recv(); // connected, and reads nothing
        drop(ws);
    });
    let mut t = WsTransport::connect(&url, Duration::from_secs(2)).unwrap();
    t.set_limits(Duration::from_secs(3));
    let start = Instant::now();
    let e = (0..200)
        .find_map(|_| t.send_binary(vec![7; 1 << 20]).err())
        .expect("the send gives up");
    assert!(e.contains("nothing gets through"), "{e}");
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    done.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn a_slow_reader_gets_the_whole_message() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        std::thread::sleep(Duration::from_secs(3)); // longer than one try to write
        let got = ws.read().unwrap().into_data();
        ws.send(tungstenite::Message::text(format!("{} {}", got.len(), got.iter().all(|b| *b == 7))))
            .unwrap();
        let _ = ws.read();
    });
    let mut t = WsTransport::connect(&url, Duration::from_secs(2)).unwrap();
    t.send_binary(vec![7; 12 << 20]).expect("a pause is not a dead link");
    let got = t.recv(Duration::from_secs(10)).unwrap();
    assert!(matches!(&got, Some(Incoming::Text(s)) if s == &format!("{} true", 12 << 20)), "{got:?}");
    drop(t);
    server.join().unwrap();
}

#[test]
fn a_link_that_dies_quietly_is_noticed_and_a_quiet_brain_is_not_dropped() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
    let (dead, wait) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let mut ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        // Says nothing of its own, but answers pings; then the link is dead.
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            let _ = ws.read();
        }
        let _ = wait.recv();
    });
    let mut t = WsTransport::connect(&url, Duration::from_secs(2)).unwrap();
    t.set_limits(Duration::from_secs(2));
    let start = Instant::now();
    let e = loop {
        match t.recv(Duration::from_millis(20)) {
            Ok(None) => assert!(start.elapsed() < Duration::from_secs(20), "never noticed"),
            Ok(Some(m)) => panic!("{m:?}"),
            Err(e) => break e,
        }
    };
    assert!(e.contains("nothing heard"), "{e}");
    assert!(start.elapsed() > Duration::from_secs(5), "dropped while it answered: {:?}", start.elapsed());
    dead.send(()).unwrap();
    server.join().unwrap();
}
