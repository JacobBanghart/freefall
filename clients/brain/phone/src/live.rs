//! Live (voice) with the brain on the phone, as the devbox brain runs it
//! with `live_delegate = true` (the phone's config): Gemini Live is only the
//! voice. It hears the user, sees the screen about once a second, and hands
//! each request to the planner with its `task` tool; when the task ends it
//! hears a `[Freefall note]` and says the result. This follows
//! `freefall/live/agent.py` (LiveAgent with VOICE_TOOLS), `live/gemini.py` and
//! `providers/gemini_live.py`; the prompt and tools are rendered from Python
//! (live_voice.json, `tests/test_phone_prompt_parity.py`).
//!
//! The client sends the same events as to the devbox brain (live.start,
//! live.stop, the microphone as audio frames) and gets the same back
//! (live.state, live.transcript, live.activity, say, the voice as audio
//! frames). A hub thread owns the client transport: the microphone goes
//! straight to the Live thread, so it keeps flowing while the planner waits
//! on Claude; everything else goes to the brain's [`Wire`](crate::wire::Wire).
//!
//! Not yet: session resumption (Gemini rotates its socket about every 10
//! minutes: Live then ends, and says so), usage and cost in the run record.
//! The brain crate opens no socket itself: the app's [`LiveConnect`] does,
//! with the key, which never comes here.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use freefall_client_core::media::{self, MediaKind};
use freefall_client_core::protocol::ev;
use freefall_client_core::transport::{Incoming, Transport};
use serde_json::{Value, json};

use crate::anthropic::base64;

/// The voice prompt and its tools (say, task), as Python renders them.
pub const VOICE: &str = include_str!("live_voice.json");
pub const MODEL: &str = "gemini-4-live";
/// The provider as live.state and Python's config name it.
pub const PROVIDER: &str = "gemini-live:gemini-4-live";
pub const URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
/// End-of-speech silence before Gemini answers (`live_silence_ms`).
pub const SILENCE_MS: u32 = 300;
/// The client's microphone and voice: PCM16 mono at this rate.
pub const AUDIO_RATE: u32 = 24_000;
/// How long Gemini may take to say the setup is complete.
const SETUP_TIMEOUT: Duration = Duration::from_secs(20);

/// Events the brain sends itself between the hub and the [`Wire`]:
/// never from or to the client.
pub const TASK: &str = "phone.live.task";
pub const RESULT: &str = "phone.live.result";
pub const NOTE: &str = "phone.live.note";

/// A WebSocket to the Live model, opened by the app (TLS, the key in a header).
pub trait LiveSocket: Send {
    fn send(&mut self, text: &str) -> Result<(), String>;
    /// The next message, waiting at most `timeout`; None when none came.
    fn recv(&mut self, timeout: Duration) -> Result<Option<String>, String>;
}

/// Opens [`LiveSocket`]s: the app's, with the key it holds. Errors never
/// carry the key.
pub trait LiveConnect: Send + Sync {
    fn connect(&self, url: &str) -> Result<Box<dyn LiveSocket>, String>;
}

// ── Gemini Live messages ──────────────────────────────────────────────────

/// The `setup` message (`build_setup_message` for the voice: audio out with
/// transcripts both ways, barge-in, low media resolution, a sliding context
/// window so audio and video run past 2 minutes).
pub fn setup(apps: &[String]) -> Value {
    let voice: Value = serde_json::from_str(VOICE).expect("live_voice.json");
    let declarations: Vec<Value> = voice["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|t| json!({"name": t["name"], "description": t["description"], "parameters": t["parameters"]}))
        .collect();
    let mut prompt = voice["prompt"].as_str().expect("prompt").to_string();
    if !apps.is_empty() {
        prompt.push_str(&crate::context::apps_voice_line(apps));
    }
    json!({"setup": {
        "model": format!("models/{MODEL}"),
        "generationConfig": {"responseModalities": ["AUDIO"], "mediaResolution": "MEDIA_RESOLUTION_LOW"},
        "systemInstruction": {"parts": [{"text": prompt}]},
        "tools": [{"functionDeclarations": declarations}],
        "outputAudioTranscription": {},
        "inputAudioTranscription": {},
        "realtimeInputConfig": {
            "activityHandling": "START_OF_ACTIVITY_INTERRUPTS",
            "automaticActivityDetection": {"silenceDurationMs": SILENCE_MS},
        },
        "contextWindowCompression": {"slidingWindow": {}},
    }})
}

/// PCM16 mono at `rate` (Gemini resamples what isn't 16 kHz).
pub fn audio(pcm: &[u8], rate: u32) -> String {
    json!({"realtimeInput": {"audio": {"mimeType": format!("audio/pcm;rate={rate}"), "data": base64(pcm)}}}).to_string()
}

pub fn video(jpeg: &[u8]) -> String {
    json!({"realtimeInput": {"video": {"mimeType": "image/jpeg", "data": base64(jpeg)}}}).to_string()
}

pub fn text(text: &str) -> String {
    json!({"realtimeInput": {"text": text}}).to_string()
}

pub fn tool_response(id: &str, name: &str, result: &Value) -> String {
    json!({"toolResponse": {"functionResponses": [{"id": id, "name": name, "response": result}]}}).to_string()
}

/// What a server message says (`GeminiLiveBackend.events`).
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    SetupComplete,
    ToolCall {
        id: String,
        name: String,
        args: Value,
    },
    /// The user started (true) or stopped speaking.
    Activity(bool),
    TranscriptIn {
        text: String,
        last: bool,
    },
    /// The user spoke over the reply: what is left of it is dropped.
    Interrupted,
    AudioOut(Vec<u8>),
    TranscriptOut(String),
    TurnComplete,
    Error(String),
}

pub fn events(msg: &Value) -> Vec<Event> {
    let mut out = Vec::new();
    if msg.get("setupComplete").is_some() {
        out.push(Event::SetupComplete);
    }
    if let Some(err) = msg.get("error") {
        let what = err["status"]
            .as_str()
            .map(str::to_string)
            .or_else(|| err.get("code").map(Value::to_string));
        out.push(Event::Error(what.unwrap_or_else(|| "error".into())));
    }
    for fc in msg["toolCall"]["functionCalls"].as_array().into_iter().flatten() {
        out.push(Event::ToolCall {
            id: match &fc["id"] {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            },
            name: fc["name"].as_str().unwrap_or("").to_string(),
            args: if fc["args"].is_object() {
                fc["args"].clone()
            } else {
                json!({})
            },
        });
    }
    if let Some(kind) = msg["voiceActivity"]["type"].as_str() {
        out.push(Event::Activity(kind == "ACTIVITY_START"));
    }
    let sc = &msg["serverContent"];
    if sc.is_object() {
        if let Some(t) = sc["inputTranscription"]["text"].as_str().filter(|t| !t.is_empty()) {
            out.push(Event::TranscriptIn {
                text: t.to_string(),
                last: sc["inputTranscription"]["finished"] == true,
            });
        }
        // Text riding on the interrupted message is the tail of the reply
        // just cut off: not shown.
        let interrupted = sc["interrupted"] == true;
        if interrupted {
            out.push(Event::Interrupted);
        }
        for part in sc["modelTurn"]["parts"].as_array().into_iter().flatten() {
            if part["thought"] == true {
                continue;
            }
            if let Some(data) = part["inlineData"]["data"].as_str().filter(|d| !d.is_empty())
                && let Some(pcm) = unbase64(data)
            {
                out.push(Event::AudioOut(pcm));
            }
            if let Some(t) = part["text"].as_str().filter(|t| !t.is_empty() && !interrupted) {
                out.push(Event::TranscriptOut(t.to_string()));
            }
        }
        if let Some(t) = sc["outputTranscription"]["text"]
            .as_str()
            .filter(|t| !t.is_empty() && !interrupted)
        {
            out.push(Event::TranscriptOut(t.to_string()));
        }
        if sc["turnComplete"] == true && sc["interactionStatus"] != "IN_PROGRESS" {
            out.push(Event::TurnComplete);
        }
    }
    out
}

/// Standard base64, padding optional; None when it isn't base64.
pub fn unbase64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// The last `n` characters of `s` (Python's `s[-n:]`).
fn tail(s: &str, n: usize) -> String {
    let skip = s.chars().count().saturating_sub(n);
    s.chars().skip(skip).collect()
}

// ── The hub: the client transport, shared by the brain and Live ──────────

/// The brain's end of the hub, a [`Transport`] for the Wire.
pub struct HubEnd {
    out: Sender<Incoming>,
    rx: Receiver<Incoming>,
}

impl Transport for HubEnd {
    fn send_text(&mut self, text: String) -> Result<(), String> {
        self.out.send(Incoming::Text(text)).map_err(|_| "client gone".into())
    }
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        self.out.send(Incoming::Binary(bytes)).map_err(|_| "client gone".into())
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(m) => Ok(Some(m)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Ok(Some(Incoming::Closed)),
        }
    }
}

/// Put the hub between the client transport `t` and the brain: the
/// returned end is the brain's. The hub thread ends with the client.
pub fn hub<T: Transport + Send + 'static>(t: T, connect: Arc<dyn LiveConnect>) -> HubEnd {
    let (out_tx, out_rx) = channel();
    let (wire_tx, wire_rx) = channel();
    let end = HubEnd {
        out: out_tx.clone(),
        rx: wire_rx,
    };
    std::thread::Builder::new()
        .name("freefall-phone-hub".into())
        .spawn(move || {
            Hub {
                t,
                connect,
                out_tx,
                out_rx,
                wire_tx,
                live: None,
                session: String::new(),
                apps: Vec::new(),
                started: Instant::now(),
            }
            .run()
        })
        .expect("spawn the phone brain's hub");
    end
}

struct Hub<T: Transport> {
    t: T,
    connect: Arc<dyn LiveConnect>,
    /// Into the client: the Wire's and Live's events.
    out_tx: Sender<Incoming>,
    out_rx: Receiver<Incoming>,
    /// Into the Wire: the client's events, and Live's task calls.
    wire_tx: Sender<Incoming>,
    /// The running Live session's inbox.
    live: Option<Sender<ToLive>>,
    session: String,
    /// The phone's apps by name, from session.create: for Live's prompt.
    apps: Vec<String>,
    started: Instant,
}

fn kind(text: &str) -> Option<(String, Value)> {
    let v: Value = serde_json::from_str(text).ok()?;
    Some((v["type"].as_str()?.to_string(), v["data"].clone()))
}

impl<T: Transport> Hub<T> {
    fn run(mut self) {
        loop {
            loop {
                match self.out_rx.try_recv() {
                    Ok(Incoming::Text(s)) => {
                        let k = kind(&s);
                        match k.as_ref().map(|(k, d)| (k.as_str(), d)) {
                            Some((RESULT, d)) => {
                                let id = d["call_id"].as_str().unwrap_or("").to_string();
                                self.tell_live(ToLive::ToolResult(id, d["result"].clone()));
                                continue;
                            }
                            Some((NOTE, d)) => {
                                self.tell_live(ToLive::Note(d["text"].as_str().unwrap_or("").to_string()));
                                continue;
                            }
                            Some((ev::SESSION_CREATED, d)) => {
                                self.session = d["session"].as_str().unwrap_or("").to_string();
                            }
                            _ => {}
                        }
                        if self.t.send_text(s).is_err() {
                            return self.end();
                        }
                    }
                    Ok(Incoming::Binary(b)) => {
                        if self.t.send_binary(b).is_err() {
                            return self.end();
                        }
                    }
                    Ok(Incoming::Closed) => {}
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return self.end(),
                }
            }
            match self.t.recv(Duration::from_millis(10)) {
                Ok(None) => {}
                Ok(Some(Incoming::Binary(b))) => match media::decode(&b) {
                    Ok((MediaKind::AudioIn, _, _, pcm)) => self.tell_live(ToLive::Audio(pcm.to_vec())),
                    Ok((MediaKind::ScreenFrame, _, _, jpeg)) => {
                        if self.live.is_some() {
                            self.tell_live(ToLive::Frame(jpeg.to_vec()));
                        }
                        let _ = self.wire_tx.send(Incoming::Binary(b));
                    }
                    _ => {
                        let _ = self.wire_tx.send(Incoming::Binary(b));
                    }
                },
                Ok(Some(Incoming::Text(s))) => match kind(&s) {
                    Some((k, d)) if k == ev::LIVE_START => self.start(&d),
                    Some((k, _)) if k == ev::LIVE_STOP => self.tell_live(ToLive::Stop),
                    // The brain's own events never come from the client.
                    Some((k, _)) if k.starts_with("phone.") => {}
                    k => {
                        if let Some((k, d)) = k
                            && k == ev::SESSION_CREATE
                        {
                            self.apps = crate::context::clean_apps(&d["apps"]);
                        }
                        let _ = self.wire_tx.send(Incoming::Text(s));
                    }
                },
                Ok(Some(Incoming::Closed)) | Err(_) => return self.end(),
            }
        }
    }

    fn end(&mut self) {
        self.tell_live(ToLive::Stop);
        let _ = self.wire_tx.send(Incoming::Closed);
    }

    fn tell_live(&mut self, m: ToLive) {
        if let Some(tx) = &self.live
            && tx.send(m).is_err()
        {
            self.live = None; // it ended on its own
        }
    }

    fn start(&mut self, d: &Value) {
        let mut emit = Emit {
            out: self.out_tx.clone(),
            session: self.session.clone(),
            n: 0,
            started: self.started,
        };
        if self.live.is_some() {
            return; // already on, as the devbox brain
        }
        if let Some(p) = d["provider"]
            .as_str()
            .filter(|p| !p.is_empty() && *p != PROVIDER && *p != "gemini-live")
        {
            emit.event(
                ev::LIVE_STATE,
                json!({"on": false, "provider": p, "error": format!("the brain on the phone has {PROVIDER} only")}),
            );
            return;
        }
        let (tx, rx) = channel();
        self.live = Some(tx);
        let live = Live {
            connect: self.connect.clone(),
            apps: self.apps.clone(),
            emit,
            inbox: rx,
            wire: self.wire_tx.clone(),
            speak: d["speak"] == true,
            user_text: String::new(),
            agent_text: String::new(),
            frame: None,
            sent_frame: None,
            busy_at: None,
            voice_seq: 0,
        };
        std::thread::Builder::new()
            .name("freefall-phone-live".into())
            .spawn(move || live.run())
            .expect("spawn the phone brain's Live");
    }
}

/// Envelopes as the brain sends them, from the hub's threads.
struct Emit {
    out: Sender<Incoming>,
    session: String,
    n: u64,
    started: Instant,
}

impl Emit {
    fn ts(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    fn event(&mut self, kind: &str, data: Value) {
        self.n += 1;
        let env = json!({"type": kind, "id": format!("evt_live_{:012x}", self.n), "session": self.session,
                         "ts": self.ts(), "data": data});
        let _ = self.out.send(Incoming::Text(env.to_string()));
    }
}

// ── The Live session ─────────────────────────────────────────────────────

enum ToLive {
    /// PCM16 mono at [`AUDIO_RATE`], from the microphone.
    Audio(Vec<u8>),
    Frame(Vec<u8>),
    /// A delegated task ended: what Gemini hears.
    Note(String),
    /// The Wire's answer to a `task` call.
    ToolResult(String, Value),
    Stop,
}

struct Live {
    connect: Arc<dyn LiveConnect>,
    apps: Vec<String>,
    emit: Emit,
    inbox: Receiver<ToLive>,
    wire: Sender<Incoming>,
    speak: bool,
    user_text: String,
    agent_text: String,
    /// The newest frame, and the last one Gemini got and when.
    frame: Option<Vec<u8>>,
    sent_frame: Option<(Vec<u8>, Instant)>,
    /// The user's speech or a tool call, lately: frames come faster.
    busy_at: Option<Instant>,
    voice_seq: u32,
}

impl Live {
    fn run(mut self) {
        let mut socket = match self.open() {
            Ok(s) => s,
            Err(e) => {
                let error: String = e
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(300)
                    .collect();
                log_line(&format!("Live startup failed: {error}"));
                self.emit.event(
                    ev::LIVE_STATE,
                    json!({"on": false, "provider": PROVIDER, "error": error}),
                );
                return;
            }
        };
        self.emit.event(
            ev::LIVE_STATE,
            json!({"on": true, "provider": PROVIDER, "fps": 1.0, "audio_rate": AUDIO_RATE}),
        );
        let why = self.serve(socket.as_mut());
        let mut state = json!({"on": false, "provider": PROVIDER});
        if let Some(e) = why {
            log_line(&format!("Live ended: {e}"));
            state["error"] = json!("live session closed");
        }
        self.emit.event(ev::LIVE_STATE, state);
    }

    fn open(&mut self) -> Result<Box<dyn LiveSocket>, String> {
        let mut socket = self.connect.connect(URL)?;
        socket.send(&setup(&self.apps).to_string())?;
        let deadline = Instant::now() + SETUP_TIMEOUT;
        while Instant::now() < deadline {
            let Some(msg) = socket.recv(Duration::from_millis(200))? else {
                continue;
            };
            let v: Value = serde_json::from_str(&msg).map_err(|_| "Gemini Live sent something not JSON")?;
            for e in events(&v) {
                match e {
                    Event::SetupComplete => return Ok(socket),
                    Event::Error(what) => return Err(format!("Gemini Live setup error: {what}")),
                    _ => {}
                }
            }
        }
        Err("Gemini Live setup timed out".into())
    }

    /// Until live.stop (None) or the socket fails (why).
    fn serve(&mut self, socket: &mut dyn LiveSocket) -> Option<String> {
        loop {
            loop {
                match self.inbox.try_recv() {
                    Ok(ToLive::Audio(pcm)) => {
                        if let Err(e) = socket.send(&audio(&pcm, AUDIO_RATE)) {
                            return Some(e);
                        }
                    }
                    Ok(ToLive::Frame(jpeg)) => self.frame = Some(jpeg),
                    Ok(ToLive::Note(note)) => {
                        if let Err(e) = socket.send(&text(&note)) {
                            return Some(e);
                        }
                    }
                    Ok(ToLive::ToolResult(id, result)) => {
                        if let Err(e) = socket.send(&tool_response(&id, "task", &result)) {
                            return Some(e);
                        }
                    }
                    Ok(ToLive::Stop) | Err(TryRecvError::Disconnected) => return None,
                    Err(TryRecvError::Empty) => break,
                }
            }
            if let Some(f) = self.next_frame()
                && let Err(e) = socket.send(&video(&f))
            {
                return Some(e);
            }
            match socket.recv(Duration::from_millis(20)) {
                Ok(None) => {}
                Ok(Some(msg)) => {
                    let Ok(v) = serde_json::from_str::<Value>(&msg) else {
                        continue;
                    };
                    for e in events(&v) {
                        if let Err(e) = self.on_event(e, socket) {
                            return Some(e);
                        }
                    }
                }
                Err(e) => return Some(e),
            }
        }
    }

    /// The newest frame when it is new and its time has come: one a second
    /// while the user speaks or a tool just ran, else one every 3 s
    /// (LiveAgent's pacing; Gemini takes 1 fps at most).
    fn next_frame(&mut self) -> Option<Vec<u8>> {
        let f = self.frame.as_ref()?;
        let busy = self.busy_at.is_some_and(|t| t.elapsed() < Duration::from_secs(4));
        let gap = Duration::from_secs(if busy { 1 } else { 3 });
        if let Some((last, at)) = &self.sent_frame
            && (last == f || at.elapsed() < gap)
        {
            return None;
        }
        let f = self.frame.take()?;
        self.sent_frame = Some((f.clone(), Instant::now()));
        Some(f)
    }

    fn on_event(&mut self, e: Event, socket: &mut dyn LiveSocket) -> Result<(), String> {
        match e {
            Event::ToolCall { id, name, args } => {
                self.busy_at = Some(Instant::now());
                let arg = |k: &str| args[k].as_str().unwrap_or("").to_string();
                match name.as_str() {
                    "say" => {
                        let said: String = arg("text").chars().take(300).collect();
                        self.emit.event(ev::SAY, json!({ "text": said }));
                        socket.send(&tool_response(&id, &name, &json!({"ok": true})))?;
                    }
                    "task" => {
                        // The Wire answers (it knows whether a task runs).
                        let op = if args["op"].is_string() {
                            arg("op")
                        } else {
                            "status".into()
                        };
                        let env = json!({"type": TASK, "data": {"call_id": id, "op": op, "text": arg("text")}});
                        let _ = self.wire.send(Incoming::Text(env.to_string()));
                    }
                    other => {
                        let result = json!({"ok": false, "error": format!("unknown tool {other}")});
                        socket.send(&tool_response(&id, &name, &result))?;
                    }
                }
            }
            Event::TranscriptIn { text, last } => {
                self.user_text = if last { text } else { self.user_text.clone() + &text };
                self.emit.event(
                    ev::LIVE_TRANSCRIPT,
                    json!({"role": "user", "text": tail(&self.user_text, 400), "final": last}),
                );
            }
            Event::TranscriptOut(text) => {
                self.agent_text.push_str(&text);
                self.emit.event(
                    ev::LIVE_TRANSCRIPT,
                    json!({"role": "agent", "text": tail(&self.agent_text, 400), "final": false}),
                );
            }
            Event::AudioOut(pcm) => {
                if self.speak {
                    self.voice_seq = self.voice_seq.wrapping_add(1);
                    let frame = media::encode(MediaKind::VoiceOut, self.emit.ts(), self.voice_seq, &pcm);
                    let _ = self.emit.out.send(Incoming::Binary(frame));
                }
            }
            Event::Activity(active) => {
                if active {
                    self.user_text.clear();
                    self.busy_at = Some(Instant::now());
                }
                self.emit
                    .event(ev::LIVE_ACTIVITY, json!({"who": "user", "active": active}));
            }
            Event::Interrupted => {
                self.agent_text.clear();
                self.emit.event(
                    ev::LIVE_ACTIVITY,
                    json!({"who": "agent", "active": false, "interrupted": true}),
                );
            }
            Event::TurnComplete => {
                if !self.agent_text.trim().is_empty() {
                    self.emit.event(
                        ev::LIVE_TRANSCRIPT,
                        json!({"role": "agent", "text": tail(&self.agent_text, 400), "final": true}),
                    );
                }
                self.agent_text.clear();
            }
            Event::Error(what) => log_line(&format!("Gemini Live error: {what}")),
            Event::SetupComplete => {}
        }
        Ok(())
    }
}

fn log_line(line: &str) {
    eprintln!("freefall-phone-brain: {line}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setup_has_the_voice_prompt_and_its_tools() {
        let s = setup(&[]);
        assert_eq!(s["setup"]["model"], "models/gemini-4-live");
        let prompt = s["setup"]["systemInstruction"]["parts"][0]["text"].as_str().unwrap();
        assert!(
            prompt.starts_with("You are Freefall's voice on the user's Android phone."),
            "{prompt}"
        );
        let names: Vec<&str> = s["setup"]["tools"][0]["functionDeclarations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["say", "task"]);
        assert_eq!(
            s["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["silenceDurationMs"],
            300
        );
        assert!(s["setup"].get("sessionResumption").is_none(), "not resumed yet");
    }

    #[test]
    fn server_messages_read_as_gemini_py_reads_them() {
        let msg = json!({"serverContent": {
            "inputTranscription": {"text": "turn on wifi", "finished": true},
            "modelTurn": {"parts": [{"thought": true, "text": "hmm"}, {"inlineData": {"data": "AAEC"}}, {"text": "On it."}]},
            "outputTranscription": {"text": " Okay"},
            "turnComplete": true,
        }});
        assert_eq!(
            events(&msg),
            [
                Event::TranscriptIn {
                    text: "turn on wifi".into(),
                    last: true
                },
                Event::AudioOut(vec![0, 1, 2]),
                Event::TranscriptOut("On it.".into()),
                Event::TranscriptOut(" Okay".into()),
                Event::TurnComplete,
            ]
        );
        let cut = json!({"serverContent": {"interrupted": true, "outputTranscription": {"text": "tail"}}});
        assert_eq!(events(&cut), [Event::Interrupted]);
        let call = json!({"toolCall": {"functionCalls": [{"id": "f1", "name": "task", "args": {"op": "delegate", "text": "x"}}]}});
        assert_eq!(
            events(&call),
            [Event::ToolCall {
                id: "f1".into(),
                name: "task".into(),
                args: json!({"op": "delegate", "text": "x"})
            }]
        );
        assert_eq!(
            events(&json!({"voiceActivity": {"type": "ACTIVITY_START"}})),
            [Event::Activity(true)]
        );
        assert_eq!(events(&json!({"setupComplete": {}})), [Event::SetupComplete]);
    }

    #[test]
    fn base64_both_ways() {
        for bytes in [&b""[..], b"f", b"fo", b"foo", b"\xff\xfe\x00"] {
            assert_eq!(unbase64(&base64(bytes)).unwrap(), bytes);
        }
        assert!(unbase64("a b").is_none());
        assert_eq!(tail("héllo", 3), "llo");
    }
}
