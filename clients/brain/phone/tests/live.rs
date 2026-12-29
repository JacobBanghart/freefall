//! Live with the brain on the phone, end to end in memory: the real client
//! core with fake OS backends, a scripted Claude, and a fake Gemini Live
//! socket. Nothing is captured, heard, touched or called.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freefall_client_core::fakes::{self, FakeHandles};
use freefall_client_core::privacy::{AxNode, CaptureScope, TargetBinding};
use freefall_client_core::protocol::brain::Speaker;
use freefall_client_core::protocol::{BrainEvent, Mode};
use freefall_client_core::safety::ConfirmPolicy;
use freefall_client_core::transport::{MemTransport, mem_pair};
use freefall_client_core::{Client, ClientConfig};
use freefall_phone_brain::live::{LiveConnect, LiveSocket};
use freefall_phone_brain::{Config, Llm, LlmReply, LlmRequest, Usage};
use serde_json::{Value, json};

const APP: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};

/// Claude: says what it picked and taps Wi-Fi, then says done.
struct Planner(Mutex<usize>);

impl Llm for Planner {
    fn stream(&self, _req: LlmRequest, on_text: &mut dyn FnMut(&str) -> bool) -> Result<LlmReply, String> {
        let mut n = self.0.lock().unwrap();
        let text = if *n == 0 {
            "say \"I'll use the home network.\"\npress #1\n"
        } else {
            std::thread::sleep(Duration::from_millis(400)); // long enough to ask for the status
            "done \"Wi-Fi is on\"\n"
        };
        *n += 1;
        on_text(text);
        Ok(LlmReply {
            text: text.into(),
            usage: Usage::default(),
            stop_reason: Some("end_turn".into()),
        })
    }
}

/// Gemini's side of the socket: what the brain sent, and what it hears next.
#[derive(Default)]
struct Server {
    sent: Vec<Value>,
    queue: VecDeque<String>,
}

struct FakeSocket(Arc<Mutex<Server>>);

impl LiveSocket for FakeSocket {
    fn send(&mut self, text: &str) -> Result<(), String> {
        let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let mut s = self.0.lock().unwrap();
        if v.get("setup").is_some() {
            s.queue.push_back(json!({"setupComplete": {}}).to_string());
        }
        s.sent.push(v);
        Ok(())
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<String>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(m) = self.0.lock().unwrap().queue.pop_front() {
                return Ok(Some(m));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

struct FakeGemini {
    server: Arc<Mutex<Server>>,
    urls: Arc<Mutex<Vec<String>>>,
}

impl LiveConnect for FakeGemini {
    fn connect(&self, url: &str) -> Result<Box<dyn LiveSocket>, String> {
        self.urls.lock().unwrap().push(url.into());
        Ok(Box::new(FakeSocket(self.server.clone())))
    }
}

struct Harness {
    c: Client<MemTransport>,
    events: Vec<BrainEvent>,
    server: Arc<Mutex<Server>>,
    last_frame: Instant,
    _handles: FakeHandles,
}

impl Harness {
    fn new(gemini: Option<FakeGemini>) -> (Harness, std::thread::JoinHandle<()>) {
        let (client_end, brain_end) = mem_pair();
        let server = gemini.as_ref().map(|g| g.server.clone()).unwrap_or_default();
        let connect = gemini.map(|g| Arc::new(g) as Arc<dyn LiveConnect>);
        let cfg = Config {
            done_model: None,
            settle: Duration::from_millis(150),
            ..Config::default()
        };
        let brain = freefall_phone_brain::spawn_with_live(brain_end, Planner(Mutex::new(0)), cfg, connect);
        let (backends, handles) = fakes::backends(Some(APP));
        *handles.tree.borrow_mut() = vec![AxNode {
            role: "button".into(),
            title: Some("Wi-Fi".into()),
            enabled: true,
            owner: Some(APP),
            rect: [100, 100, 300, 60],
            ..Default::default()
        }];
        let mut ccfg = ClientConfig::new("freefall-android/0.1");
        ccfg.mode = Mode::DryRun;
        ccfg.confirm = ConfirmPolicy::Ask;
        ccfg.live = true;
        ccfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
        let mut c: Client<MemTransport> = Client::new(ccfg, client_end, backends);
        c.start(Duration::from_secs(2)).expect("session");
        c.send_front(Some("FixtureApp".into())).unwrap();
        let h = Harness {
            c,
            events: Vec::new(),
            server,
            last_frame: Instant::now() - Duration::from_secs(1),
            _handles: handles,
        };
        (h, brain)
    }

    /// Pump the client (with a frame every 50 ms) until `done` holds.
    fn until(&mut self, what: &str, mut done: impl FnMut(&Harness) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            assert!(Instant::now() < deadline, "no {what}: {:#?}", self.events);
            if self.last_frame.elapsed() >= Duration::from_millis(50) {
                self.c.capture_once().unwrap();
                self.last_frame = Instant::now();
            }
            if let Some(e) = self.c.pump(Duration::from_millis(10)).expect("pump") {
                self.events.push(e);
            }
        }
    }

    fn hear(&self, msg: Value) {
        self.server.lock().unwrap().queue.push_back(msg.to_string());
    }

    fn sent(&self, f: impl Fn(&Value) -> bool) -> Option<Value> {
        self.server.lock().unwrap().sent.iter().find(|v| f(v)).cloned()
    }

    fn live_on(&self) -> Option<bool> {
        self.events.iter().rev().find_map(|e| match e {
            BrainEvent::LiveState(l) => Some(l.on),
            _ => None,
        })
    }
}

#[test]
fn live_hears_a_request_runs_it_on_the_phone_and_says_how_it_went() {
    let gemini = FakeGemini {
        server: Arc::default(),
        urls: Arc::default(),
    };
    let urls = gemini.urls.clone();
    let (mut h, brain) = Harness::new(Some(gemini));
    h.c.live_start(None, true).unwrap();
    h.until("live.state on", |h| h.live_on() == Some(true));
    assert!(urls.lock().unwrap()[0].starts_with("wss://generativelanguage.googleapis.com/"));
    let setup = h.sent(|v| v.get("setup").is_some()).unwrap();
    assert_eq!(setup["setup"]["tools"][0]["functionDeclarations"][1]["name"], "task");

    // The microphone goes to Gemini as it comes, and so do frames.
    h.c.send_audio(&[1, -1, 2, -2]).unwrap();
    h.until("audio at Gemini", |h| {
        h.sent(|v| v["realtimeInput"]["audio"].is_object()).is_some()
    });
    let a = h.sent(|v| v["realtimeInput"]["audio"].is_object()).unwrap();
    assert_eq!(a["realtimeInput"]["audio"]["mimeType"], "audio/pcm;rate=24000");
    assert_eq!(a["realtimeInput"]["audio"]["data"], "AQD//wIA/v8=");
    h.until("a frame at Gemini", |h| {
        h.sent(|v| v["realtimeInput"]["video"].is_object()).is_some()
    });

    // Gemini hears the request and hands it to the planner.
    h.hear(json!({"voiceActivity": {"type": "ACTIVITY_START"}}));
    h.hear(json!({"serverContent": {"inputTranscription": {"text": "turn on wifi", "finished": true}}}));
    h.hear(json!({"toolCall": {"functionCalls": [{"id": "f1", "name": "task", "args": {"op": "delegate", "text": "turn on wifi"}}]}}));
    h.until("the heard request", |h| {
        h.events.iter().any(
            |e| matches!(e, BrainEvent::LiveTranscript(t) if t.role == Speaker::User && t.text == "turn on wifi" && t.is_final == Some(true)),
        )
    });
    let reply = |h: &Harness| h.sent(|v| v["toolResponse"]["functionResponses"][0]["id"] == "f1");
    h.until("the task call's answer", |h| reply(h).is_some());
    assert_eq!(
        reply(&h).unwrap()["toolResponse"]["functionResponses"][0]["response"]["ok"],
        true
    );

    // What the planner says on the way reaches Gemini, which speaks for it,
    // and so do its steps when Gemini asks what it is doing.
    h.until("the planner's say", |h| {
        h.sent(|v| v["realtimeInput"]["text"] == "[Freefall note] I'll use the home network.")
            .is_some()
    });
    h.hear(json!({"toolCall": {"functionCalls": [{"id": "f2", "name": "task", "args": {"op": "status"}}]}}));
    let status = |h: &Harness| h.sent(|v| v["toolResponse"]["functionResponses"][0]["id"] == "f2");
    h.until("the status", |h| status(h).is_some());
    let told = &status(&h).unwrap()["toolResponse"]["functionResponses"][0]["response"];
    assert_eq!(told["tasks"][0]["title"], "turn on wifi");
    assert_eq!(told["now"]["said"], json!(["I'll use the home network."]));

    // The task runs on the phone brain and Gemini hears how it ended.
    let note = |h: &Harness| {
        h.sent(|v| {
            v["realtimeInput"]["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("[Freefall note] Delegated"))
        })
    };
    h.until("the note", |h| note(h).is_some());
    assert_eq!(
        note(&h).unwrap()["realtimeInput"]["text"],
        "[Freefall note] Delegated task #1 ended (done): Wi-Fi is on"
    );
    assert!(
        h.events
            .iter()
            .any(|e| matches!(e, BrainEvent::Commands(b) if b.cmds[0].line == "press #1"))
    );
    assert!(
        h.events
            .iter()
            .any(|e| matches!(e, BrainEvent::TaskUpdated(t) if t.state == "done"))
    );

    // Its spoken answer comes back to the app: the transcript and the voice.
    h.hear(
        json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"data": "AAEC"}}]},
                  "outputTranscription": {"text": "Wi-Fi is on."}, "turnComplete": true}}),
    );
    h.until("the answer", |h| {
        h.events.iter().any(
            |e| matches!(e, BrainEvent::LiveTranscript(t) if t.role == Speaker::Agent && t.text == "Wi-Fi is on." && t.is_final == Some(true)),
        )
    });
    h.until("the voice", |h| !h.c.voice.is_empty());
    assert_eq!(h.c.voice[0], [0, 1, 2]);

    // Barge-in reaches the app, and Live stops when asked.
    h.hear(json!({"serverContent": {"interrupted": true}}));
    h.until("the barge-in", |h| {
        h.events
            .iter()
            .any(|e| matches!(e, BrainEvent::LiveActivity(a) if a.who == Speaker::Agent && a.interrupted == Some(true)))
    });
    h.c.live_stop().unwrap();
    h.until("live.state off", |h| h.live_on() == Some(false));
    drop(h);
    brain.join().unwrap();
}

#[test]
fn other_tool_calls_are_answered() {
    let gemini = FakeGemini {
        server: Arc::default(),
        urls: Arc::default(),
    };
    let (mut h, brain) = Harness::new(Some(gemini));
    h.c.live_start(None, false).unwrap();
    h.until("live.state on", |h| h.live_on() == Some(true));
    h.hear(json!({"toolCall": {"functionCalls": [{"id": "a", "name": "task", "args": {"op": "status"}}]}}));
    let answer = |h: &Harness, id: &str| {
        h.sent(|v| v["toolResponse"]["functionResponses"][0]["id"] == id)
            .map(|v| v["toolResponse"]["functionResponses"][0]["response"].clone())
    };
    h.until("status", |h| answer(h, "a").is_some());
    assert_eq!(answer(&h, "a").unwrap(), json!({"ok": true, "tasks": []}));
    h.hear(json!({"toolCall": {"functionCalls": [{"id": "b", "name": "act", "args": {"lines": ["press #1"]}}]}}));
    h.until("act refused", |h| answer(h, "b").is_some());
    assert_eq!(answer(&h, "b").unwrap()["error"], "unknown tool act");
    h.hear(json!({"toolCall": {"functionCalls": [{"id": "c", "name": "say", "args": {"text": "Hello"}}]}}));
    h.until("say", |h| {
        h.events
            .iter()
            .any(|e| matches!(e, BrainEvent::Say(s) if s.text == "Hello"))
    });
    h.c.live_stop().unwrap();
    h.until("live.state off", |h| h.live_on() == Some(false));
    drop(h);
    brain.join().unwrap();
}

#[test]
fn without_a_gemini_key_live_says_so() {
    let (mut h, brain) = Harness::new(None);
    h.c.live_start(None, true).unwrap();
    h.until("live.state", |h| h.live_on().is_some());
    let error = h
        .events
        .iter()
        .find_map(|e| match e {
            BrainEvent::LiveState(l) => l.error.clone(),
            _ => None,
        })
        .unwrap();
    assert!(error.contains("gemini_key"), "{error}");
    drop(h);
    brain.join().unwrap();
}
