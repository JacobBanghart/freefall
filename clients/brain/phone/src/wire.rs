//! The brain's end of the client protocol: what the Android client sends
//! (session.create, memory.set, input.text.append, frames and their
//! media.frame.meta, ax.elements, client.state, command results, confirm
//! replies, input.nack) is kept here; what the brain says goes out as the
//! Python brain says it (`server/session.py`, `server/dispatch.py`).
//!
//! One thread owns it: the planner pumps it while it waits for a result,
//! an answer or a frame, so a stop or a new request is seen during a task.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use freefall_client_core::media::{self, MediaKind};
use freefall_client_core::protocol::ev;
use freefall_client_core::transport::{Incoming, Transport};
use serde_json::{Value, json};

use crate::elements::{self, Table};
use crate::live;

/// The newest screenshot, with its size and times.
#[derive(Debug, Clone)]
pub struct Frame {
    pub seq: u64,
    pub jpeg: Vec<u8>,
    pub width: i64,
    pub height: i64,
    /// When the pixels were captured, on the client's clock (the same clock
    /// as a command result's `at`).
    pub captured: Option<f64>,
    /// Brain seconds when it arrived (the turn context's "captured at t=").
    pub t: f64,
}

/// A request for a task: typed, or handed over by Live (`task delegate`).
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub text: String,
    /// From Live: its `[Freefall note]` follows when the task ends.
    pub delegated: bool,
}

pub struct Wire<T: Transport> {
    t: T,
    started: Instant,
    ids: u64,
    serial: u64,
    pub session: String,
    /// The session's mode from session.create; every command carries it.
    pub mode: String,
    /// Binary frames waiting for their media.frame.meta, by seq.
    pending: VecDeque<(u64, f64, Vec<u8>)>,
    pub frame: Option<Frame>,
    /// Frames whose pixels differ from the frame before (the ring's
    /// `changes`): the repeat guard and the done check read it.
    pub changes: u64,
    pub table: Option<Table>,
    /// client.state: the app in front (only one Freefall may use).
    pub front: Option<String>,
    pub memory: String,
    /// The phone's apps by name (session.create `apps`).
    pub apps: Vec<String>,
    /// Requests not started yet.
    pub requests: VecDeque<Request>,
    /// A task runs: a request typed meanwhile is refused.
    pub busy: bool,
    /// Live handed over the running task: it says what the planner says.
    pub delegated: bool,
    /// The running task and its last steps, for Live's `task status`.
    pub progress: Value,
    /// The user's Stop (computer.input.nack), until the task ends.
    pub stopped: bool,
    pub closed: bool,
    results: HashMap<String, Value>,
    replies: HashMap<String, bool>,
    label: String,
}

impl<T: Transport> Wire<T> {
    pub fn new(t: T) -> Self {
        Wire {
            t,
            started: Instant::now(),
            ids: 0,
            serial: 0,
            session: String::new(),
            mode: "dry-run".into(),
            pending: VecDeque::new(),
            frame: None,
            changes: 0,
            table: None,
            front: None,
            memory: String::new(),
            apps: Vec::new(),
            requests: VecDeque::new(),
            busy: false,
            delegated: false,
            progress: Value::Null,
            stopped: false,
            closed: false,
            results: HashMap::new(),
            replies: HashMap::new(),
            label: String::new(),
        }
    }

    /// Brain seconds since the session began.
    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn emit(&mut self, kind: &str, data: Value) {
        self.ids += 1;
        let env = json!({
            "type": kind,
            "id": format!("evt_{:016x}", self.ids),
            "session": self.session,
            "ts": self.now(),
            "data": data,
        });
        if self.t.send_text(env.to_string()).is_err() {
            self.closed = true;
        }
    }

    pub fn set_label(&mut self, label: &str) {
        if self.label != label {
            self.label = label.to_string();
            self.emit(ev::LABEL_UPDATED, json!({ "label": label }));
        }
    }

    pub fn error(&mut self, code: &str, message: &str) {
        self.emit(ev::ERROR, json!({ "code": code, "message": message }));
    }

    /// Handle at most one message, waiting up to `timeout`. False when none came.
    pub fn pump(&mut self, timeout: Duration) -> bool {
        if self.closed {
            return false;
        }
        match self.t.recv(timeout) {
            Ok(None) => false,
            Ok(Some(Incoming::Closed)) | Err(_) => {
                self.closed = true;
                self.stopped = true;
                false
            }
            Ok(Some(Incoming::Binary(b))) => {
                self.media(&b);
                true
            }
            Ok(Some(Incoming::Text(text))) => {
                if let Err(e) = self.receive(&text) {
                    self.error("bad_event", &e);
                }
                true
            }
        }
    }

    /// Handle everything already queued, without waiting.
    pub fn drain(&mut self) {
        while self.pump(Duration::ZERO) {}
    }

    /// Pump until `done` holds, the deadline passes or the client is gone.
    pub fn wait_until(&mut self, deadline: Instant, mut done: impl FnMut(&Self) -> bool) -> bool {
        loop {
            if done(self) {
                return true;
            }
            let now = Instant::now();
            if self.closed || now >= deadline {
                return false;
            }
            self.pump((deadline - now).min(Duration::from_millis(100)));
        }
    }

    fn media(&mut self, bytes: &[u8]) {
        let Ok((MediaKind::ScreenFrame, _ts, seq, jpeg)) = media::decode(bytes) else {
            return; // audio: live::hub takes it
        };
        let t = self.now();
        self.pending.push_back((u64::from(seq), t, jpeg.to_vec()));
        while self.pending.len() > 4 {
            self.pending.pop_front();
        }
    }

    fn receive(&mut self, text: &str) -> Result<(), String> {
        let env: Value = serde_json::from_str(text).map_err(|_| "invalid JSON")?;
        let kind = env["type"].as_str().ok_or("no event type")?;
        let d = &env["data"];
        match kind {
            ev::SESSION_CREATE => {
                self.mode = d["mode"].as_str().unwrap_or("dry-run").to_string();
                self.apps = crate::context::clean_apps(&d["apps"]);
                self.session = format!(
                    "s_phone_{:08x}",
                    std::process::id() ^ self.started.elapsed().subsec_nanos()
                );
                let session = self.session.clone();
                self.emit(
                    ev::SESSION_CREATED,
                    json!({"session": session, "brain": "freefall-phone/0.2", "provider": null, "decider": "local"}),
                );
                self.set_label("Listening");
            }
            ev::FRAME_META => {
                let seq = d["seq"].as_u64().ok_or("invalid frame metadata")?;
                if let Some(i) = self.pending.iter().position(|(s, _, _)| *s == seq) {
                    let (seq, t, jpeg) = self.pending.remove(i).unwrap();
                    self.pending.retain(|(s, _, _)| *s > seq);
                    let changed = self.frame.as_ref().is_none_or(|f| f.jpeg != jpeg);
                    if changed {
                        self.changes += 1;
                    }
                    self.frame = Some(Frame {
                        seq,
                        jpeg,
                        width: d["width"].as_i64().unwrap_or(0),
                        height: d["height"].as_i64().unwrap_or(0),
                        captured: d["captured"].as_f64(),
                        t,
                    });
                }
            }
            ev::AX_ELEMENTS => {
                if d["unchanged"] == Value::Bool(true) {
                    // The table it names still holds for a newer frame.
                    if let Some(t) = self.table.as_mut()
                        && d["table"].as_str() == Some(t.table.as_str())
                        && d["frame"] == json!([t.width, t.height])
                    {
                        t.frame_seq = t.frame_seq.max(d["frame_seq"].as_u64().unwrap_or(0));
                    }
                } else {
                    self.table = Some(elements::parse_table(d)?);
                }
            }
            ev::CLIENT_STATE => {
                self.front = d["frontmost_app"].as_str().map(str::to_string);
            }
            ev::MEMORY_SET => {
                let text = d["text"].as_str().ok_or("invalid memory")?;
                self.memory = text.trim().to_string();
            }
            ev::INPUT_TEXT_APPEND => {
                let text = d["text"].as_str().map(str::trim).unwrap_or("");
                if text.is_empty() {
                    return Err("empty task".into());
                }
                if self.busy || !self.requests.is_empty() {
                    self.error("busy", "Busy: stop the active task first");
                } else {
                    self.requests.push_back(Request {
                        text: text.to_string(),
                        delegated: false,
                    });
                }
            }
            ev::COMMAND_RESULTS => {
                for r in d["results"].as_array().into_iter().flatten() {
                    if let Some(id) = r["cmd_id"].as_str() {
                        self.results.insert(id.to_string(), r.clone());
                    }
                }
            }
            ev::CONFIRM_REPLY => {
                let id = d["confirm_id"].as_str().ok_or("invalid confirm reply")?;
                self.replies.insert(id.to_string(), d["approved"] == Value::Bool(true));
            }
            ev::INPUT_NACK => self.stopped = true,
            ev::LIVE_START => {
                // With a Gemini key, live::hub answers live.start before it gets here.
                self.emit(
                    ev::LIVE_STATE,
                    json!({"on": false, "error": "Live on the phone needs \"gemini_key\" in freefall.json"}),
                );
            }
            live::TASK => self.live_task(d),
            ev::LIVE_STOP
            | ev::AX_RESULT
            | ev::ROUTINES_SET
            | ev::TASK_ACTIVATE
            | ev::TASK_DISMISS
            | ev::TASK_FINISH => {}
            ev::INPUT_AUDIO_END => self.error("audio", "Speech needs the devbox brain; type the request"),
            other => return Err(format!("unknown event {other}")),
        }
        Ok(())
    }

    /// Live's `task` call (`LiveAgent.tool_task`), answered to Live through
    /// the hub: delegate starts a task, stop stops the running one.
    fn live_task(&mut self, d: &Value) {
        let text = d["text"].as_str().unwrap_or("").trim().to_string();
        let result = match d["op"].as_str().unwrap_or("status") {
            "delegate" if text.is_empty() => json!({"ok": false, "error": "delegate needs text"}),
            "delegate" if self.busy || !self.requests.is_empty() => {
                json!({"ok": false, "error": "Busy: a task is running; stop it first"})
            }
            "delegate" => {
                self.requests.push_back(Request { text, delegated: true });
                json!({"ok": true, "state": "active", "note": "the planner is working; you will get a note when it ends"})
            }
            "stop" => {
                if self.busy {
                    self.stopped = true;
                }
                json!({"ok": true})
            }
            "add" => {
                json!({"ok": false, "error": "the phone runs one task at a time and keeps no list: delegate it when it's time"})
            }
            _ => {
                if self.busy {
                    json!({"ok": true, "tasks": [self.progress["task"]], "now": self.progress["now"]})
                } else {
                    json!({"ok": true, "tasks": []})
                }
            }
        };
        self.emit(live::RESULT, json!({"call_id": d["call_id"], "result": result}));
    }

    /// Send one line to the client and wait for its result: `Ok(at)` with
    /// the client's time it ran, or the client's error. `element` is the
    /// table and number of an element line.
    pub fn run_line(
        &mut self,
        line: &str,
        frame_seq: u64,
        element: Option<(String, i64)>,
        timeout: Duration,
    ) -> Result<Option<f64>, String> {
        self.serial += 1;
        let cmd_id = format!("c_{:012}", self.serial);
        let mut item = json!({
            "cmd_id": cmd_id, "line": line, "seq": frame_seq, "frame_seq": frame_seq, "mode": self.mode,
        });
        if let Some((table, n)) = element {
            item["element"] = json!({"table": table, "n": n});
        }
        self.set_label("Working");
        self.emit(ev::COMMANDS, json!({ "cmds": [item] }));
        let deadline = Instant::now() + timeout;
        // A stop does not wait out the timeout: the client drops its queue.
        self.wait_until(deadline, |w| w.results.contains_key(&cmd_id) || w.stopped);
        let Some(r) = self.results.remove(&cmd_id) else {
            return Err(if self.closed {
                "the client went away"
            } else {
                "no acknowledgement"
            }
            .into());
        };
        if r["ok"] == Value::Bool(true) {
            Ok(r["at"].as_f64())
        } else {
            Err(r["error"].as_str().unwrap_or("failed").to_string())
        }
    }

    /// Ask the user (confirm.request) and wait for Approve or Deny. No
    /// answer within the countdown, a stop or a closed session is a no.
    pub fn confirm(&mut self, summary: &str, countdown_s: f64) -> bool {
        self.serial += 1;
        let id = format!("k_{:012}", self.serial);
        self.set_label("Waiting for you");
        self.emit(
            ev::CONFIRM_REQUEST,
            json!({"confirm_id": id, "summary": summary, "countdown_s": countdown_s}),
        );
        // A little past the client's own countdown, which answers no itself.
        let deadline = Instant::now() + Duration::from_secs_f64(countdown_s + 5.0);
        self.wait_until(deadline, |w| w.replies.contains_key(&id) || w.stopped);
        self.set_label("Working");
        self.replies.remove(&id).unwrap_or(false) && !self.stopped
    }
}
