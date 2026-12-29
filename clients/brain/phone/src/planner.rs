//! One task, turn by turn: the essentials of `freefall/brain/loop.py` and
//! the session's dispatch (`server/dispatch.py`) for a phone. Each turn the
//! model sees the newest screenshot and the turn context, writes command
//! lines, and each line is checked (safety.rs), asked about when it must
//! be, and run on the client one at a time. The task ends with `done` (and
//! the done check), a question, a stop, or a guard: max_turns, max_seconds,
//! the repeat and cycle guards, and refusals in a row.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use freefall_client_core::protocol::ev;
use freefall_client_core::transport::Transport;
use freefall_gate::{Platform, Rules};
use freefall_lines::commands::{LineParser, PIXELS};
use freefall_lines::{Command, Parsed};
use freefall_pycompat::text::{lower, repr};
use serde_json::{Value, json};

use crate::Config;
use crate::context::{self, Turn};
use crate::done;
use crate::elements::Table;
use crate::live;
use crate::llm::{Image, Llm, LlmRequest, Usage};
use crate::record::Record;
use crate::safety::{self, Verdict};
use crate::wire::{Frame, Wire};

/// Lines that change something in the app (`MUTATING`).
const MUTATING: &[&str] = &[
    "click", "double", "drag", "type", "press", "hold", "scroll", "open", "copy", "el_press", "el_type", "el_focus",
];
/// Lines the client runs.
const CLIENT: &[&str] = &[
    "move", "click", "double", "drag", "scroll", "type", "press", "hold", "release", "wait", "open", "el_press",
    "el_type", "el_focus",
];
const TEXT_ROLES: &[&str] = &[
    "AXTextField",
    "AXTextArea",
    "AXSearchField",
    "AXComboBox",
    "field",
    "combobox",
];
const CYCLE_PERIODS: [usize; 2] = [2, 3];
const CYCLE_ROUNDS: usize = 3;
const CYCLE_MAX_WARNINGS: u32 = 3;
/// The screen loop guard (`SCREEN_LOOP_*` in loop.py): the last 6 turns
/// (waits too) on at most 2 screens warn; after that, 4 turns in a row on at
/// most 2 end the task as stuck.
const SCREEN_LOOP_TURNS: usize = 6;
const SCREEN_LOOP_SCREENS: usize = 2;
const SCREEN_LOOP_MORE: usize = 4;
/// The same text typed this often in one task gets one hint (`SAME_TEXT_HINT`).
const SAME_TEXT_HINT: u32 = 3;
/// How many of the last steps Live is told (`STATUS_STEPS`).
const STATUS_STEPS: usize = 8;
/// Turns in a row with no command that could run before the task ends as
/// stuck; the guards above skip such turns (MAX_EMPTY_TURNS in loop.py).
const MAX_EMPTY_TURNS: u32 = 5;
/// After a text tool call has given its command, the rest of the reply is
/// only read for its token counts, this long (REPLY_TAIL_S in loop.py).
const REPLY_TAIL: Duration = Duration::from_millis(1500);
/// Refusals in a row the planner may work around before the task stops.
const MAX_RECOVERIES: u32 = 2;
/// Done claims the done check may send back in one task; the next one ends the
/// task as unverified, with the claim (a multi-step report looped 60 turns).
const MAX_DONE_DOUBTS: u32 = 2;
/// A task that ends stuck or out of steps or time gets one more model call,
/// with no actions, for a plain report (`CLOSING_REPORT_PROMPT` in loop.py).
const CLOSING_REPORT_STATUSES: &[&str] = &["stuck", "max_turns", "timeout"];
pub const CLOSING_REPORT_PROMPT: &str = "You were operating the user's device to do a task, and the task has ended \
without finishing. You can no longer act. Write one or two short, plain sentences to the user: what you could not \
do and why, from what you saw on screen and the steps you ran. Start with \"I couldn't\". No commands, no markup, \
no apology.";
/// After a stale or off-target refusal, how long to wait for the screen to update
/// (Python's FRESH_FRAME_WAIT_S).
const FRESH_FRAME_WAIT: Duration = Duration::from_secs(5);
/// A screen that moved waits this long without a change before the next
/// frame is read, at most OPEN_SETTLE_MAX (OPEN_QUIET_S in loop.py).
const OPEN_QUIET: Duration = Duration::from_millis(300);
const OPEN_SETTLE_MAX: Duration = Duration::from_secs(2);
const MODIFIER_KEYS: &[&str] = &["cmd", "control", "option", "shift", "fn"];

/// How a task ended, as the Python brain's RunResult says it.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// done | asked | unverified | max_turns | timeout | stopped | stuck | error | cancelled
    pub status: String,
    pub summary: String,
    pub error: Option<String>,
    pub turns: u32,
    pub commands: u32,
    pub failed_model: String,
    /// `summary` is the closing report of a run that did not finish.
    pub closing_report: bool,
}

impl Outcome {
    fn new(status: &str) -> Outcome {
        Outcome {
            status: status.into(),
            summary: String::new(),
            error: None,
            turns: 0,
            closing_report: false,
            commands: 0,
            failed_model: String::new(),
        }
    }
}

/// What a line leaves the rest of the turn to do.
enum Flow {
    Next,
    /// A line was refused or failed: the rest of this turn does not run.
    EndTurn,
    /// The task stops (the user's Stop, or refusals in a row); the reason.
    Stop(String),
}

/// A screen for the screen loop guard: its element names and the values shown.
type Screen = (BTreeSet<String>, BTreeMap<String, String>);

/// Two element tables are the same screen when this share of their element
/// names is in both (`SAME_SCREEN` in loop.py).
const SAME_SCREEN: f64 = 0.6;

/// `screen_key`: the element names (role and name, without the #id and
/// position, which shift while a page slides) and the values shown.
fn screen_key(lines: &[String]) -> Screen {
    let mut names = BTreeSet::new();
    let mut values = BTreeMap::new();
    for line in lines {
        let mut l = line.as_str();
        if let Some(rest) = l.strip_prefix('#') {
            if let Some((id, rest)) = rest.split_once(' ') {
                if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                    l = rest;
                }
            }
        }
        if let Some((head, pos)) = l.rsplit_once(" @") {
            let num = |v: &str| !v.is_empty() && v.trim_start_matches('-').chars().all(|c| c.is_ascii_digit());
            if pos.split_once(',').is_some_and(|(x, y)| num(x) && num(y)) {
                l = head;
            }
        }
        match l.split_once(" = \"") {
            Some((name, value)) => {
                names.insert(name.to_string());
                values.insert(name.to_string(), value.to_string());
            }
            None => {
                names.insert(l.to_string());
            }
        }
    }
    (names, values)
}

fn same_screen(a: &BTreeSet<String>, b: &BTreeSet<String>) -> bool {
    let both = a.intersection(b).count() as f64;
    let any = a.union(b).count().max(1) as f64;
    both >= SAME_SCREEN * any
}

/// `screen_loop`: how many screens these turns were on, or 0 when one showed
/// a value change since the last turn on that screen (progress).
fn screen_loop(keys: &[Screen]) -> usize {
    let mut seen: Vec<&Screen> = Vec::new();
    for key in keys {
        match seen.iter().position(|(n, _)| same_screen(&key.0, n)) {
            Some(i) => {
                let last = &seen[i].1;
                if last.iter().any(|(k, v)| key.1.get(k).is_some_and(|w| w != v)) {
                    return 0;
                }
                seen[i] = key;
            }
            None => seen.push(key),
        }
    }
    seen.len()
}

fn redact_typed(line: &str) -> String {
    if matches!(line.split(' ').next(), Some("type" | "write")) {
        "type [redacted]".into()
    } else {
        line.to_string()
    }
}

/// The line as a stop reason names it: typed text redacted (dispatch.py).
fn redact_line(cmd: &Command) -> String {
    if ["type", "el_type", "write"].contains(&cmd.verb.as_str()) {
        "type [redacted]".into()
    } else {
        cmd.raw.clone()
    }
}

/// A client refusal the planner can work around, and how (`RECOVERY_HINTS`).
fn recovery_hint(code: &str) -> Option<&'static str> {
    Some(match code {
        "stale_target" => "the screen changed before it ran. Use this turn's screenshot and elements.",
        "no_target_app" => "no app is receiving input yet. Write open \"App name\" for the app you need.",
        "open_not_found" => {
            "no app has that name on this phone. Use the exact app name, or do the job in an app that is already open."
        }
        "off_target_window" => {
            "the app you work in is not in front (a Back or Home may have left it), so nothing ran. Write open \"App name\" to bring it back, then go on."
        }
        "off_target_app" => {
            "this session is limited to one app, so another app cannot be opened. Do the task inside the shared app, or tell the user with say what you need them to share."
        }
        "element_disabled" => "that element is disabled right now. Look at the screenshot for what must happen first.",
        "off_target_element" => "that element is not in the app you are working in. Use the elements listed this turn.",
        "accessibility" => {
            "Android would not do that on the element; an earlier line may have changed the screen. Use this turn's screenshot and elements."
        }
        _ => return None,
    })
}

/// `failure_message`: what the user sees when a task ends without `done`.
pub fn failure_message(o: &Outcome) -> String {
    let reason = o
        .error
        .as_deref()
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let with = |head: String| {
        if reason.is_empty() {
            head
        } else {
            format!("{head}: {reason}")
        }
    };
    let text = match o.status.as_str() {
        "error" if !o.failed_model.is_empty() => with(format!("Model call failed ({})", o.failed_model)),
        "error" => with("Task failed".into()),
        "max_turns" => format!(
            "Out of steps: stopped after {} {}, the step limit (max_turns), without finishing. Say \"continue\" to go on.",
            o.turns,
            if o.turns == 1 { "step" } else { "steps" }
        ),
        "timeout" => {
            "Out of time: the task used its time limit (max_seconds) without finishing. Say \"continue\" to go on."
                .into()
        }
        "stuck" => "Stopped: the same actions kept repeating without progress".into(),
        "stopped" | "cancelled" if !o.summary.is_empty() && o.summary != "stopped" => {
            format!("Task stopped: {}", o.summary)
        }
        "stopped" | "cancelled" => "Task stopped".into(),
        _ => with("Task ended without verification".into()),
    };
    if o.closing_report && !o.summary.is_empty() {
        // The model's closing report: what it found and could not do.
        let report = o.summary.split_whitespace().collect::<Vec<_>>().join(" ");
        return format!("{text} {report}").chars().take(500).collect();
    }
    text.chars().take(300).collect()
}

pub struct Task<'a, T: Transport, L: Llm> {
    w: &'a mut Wire<T>,
    llm: &'a L,
    cfg: &'a Config,
    rec: &'a mut Record,
    id: u64,
    title: String,
    started: Instant,
    /// Time spent waiting on the user (asks, confirmations): not counted.
    ask_wait: Duration,
    /// Done claims the done check sent back this task.
    done_doubted: u32,
    gate: Rules,
    confirmed: Vec<String>,
    feedback: Vec<String>,
    notes: Vec<String>,
    said: Vec<String>,
    /// The element that has keyboard focus as planned (`_focus`).
    focus: Option<Value>,
    done_summary: Option<String>,
    turn_verbs: BTreeSet<String>,
    ask_turn: bool,
    turn_actions: Vec<String>,
    prev_actions: Vec<String>,
    repeat_streak: u32,
    repeat_blocked: Vec<String>,
    history: Vec<Vec<String>>,
    cycle_warned_at: Option<usize>,
    cycle_warnings: u32,
    /// The screen each acting turn acted on (`screen_key` of its table), and
    /// this turn's.
    screens: Vec<Screen>,
    turn_screen: Option<Screen>,
    screen_warned_at: Option<usize>,
    recoveries: u32,
    /// The last line that changed something and ran: (line, client time it
    /// ran, the frame change count before it).
    last_action: Option<(Command, Option<f64>, u64)>,
    opened: bool,
    usage: Usage,
    cut_off: u64,
    pseudo_tool: u64,
    /// The last turn had no command that could run, and how many in a row.
    empty_turn: bool,
    empty_streak: u32,
    /// What this task asked the user so far.
    questions: BTreeSet<String>,
    /// How often this task typed each text.
    typed: BTreeMap<String, u32>,
    prompt_id: &'static str,
}

impl<'a, T: Transport, L: Llm> Task<'a, T, L> {
    pub fn new(w: &'a mut Wire<T>, llm: &'a L, cfg: &'a Config, rec: &'a mut Record, id: u64, title: &str) -> Self {
        Task {
            w,
            llm,
            cfg,
            rec,
            id,
            title: title.to_string(),
            started: Instant::now(),
            ask_wait: Duration::ZERO,
            done_doubted: 0,
            // Android keys read like Linux ones (the Python gate: every platform but macOS).
            gate: Rules::new(Platform::Linux),
            confirmed: Vec::new(),
            feedback: Vec::new(),
            notes: Vec::new(),
            said: Vec::new(),
            focus: None,
            done_summary: None,
            turn_verbs: BTreeSet::new(),
            ask_turn: false,
            turn_actions: Vec::new(),
            prev_actions: Vec::new(),
            repeat_streak: 0,
            repeat_blocked: Vec::new(),
            history: Vec::new(),
            cycle_warned_at: None,
            cycle_warnings: 0,
            screens: Vec::new(),
            turn_screen: None,
            screen_warned_at: None,
            recoveries: 0,
            last_action: None,
            opened: false,
            usage: Usage::default(),
            cut_off: 0,
            pseudo_tool: 0,
            empty_turn: false,
            empty_streak: 0,
            questions: BTreeSet::new(),
            typed: BTreeMap::new(),
            prompt_id: "",
        }
    }

    fn elapsed(&self) -> f64 {
        self.started.elapsed().saturating_sub(self.ask_wait).as_secs_f64()
    }

    /// Run the task to its end, tell the client, and log the run.
    pub fn run(mut self) -> Outcome {
        self.w.busy = true;
        self.w.stopped = false;
        self.tell_progress();
        let state = json!({"task_id": self.id, "title": self.title, "state": "active", "notes": [], "origin": "user"});
        self.w.emit(ev::TASK_UPDATED, state);
        self.w.set_label("Thinking");
        let mut o = self.turns();
        if CLOSING_REPORT_STATUSES.contains(&o.status.as_str()) && o.summary.is_empty() && !self.w.stopped {
            o.summary = self.closing_report(&o);
            o.closing_report = !o.summary.is_empty();
        }
        if o.status == "stopped" && self.w.stopped && o.summary.is_empty() {
            // The user's own Stop, as the Python session logs it.
            o.status = "cancelled".into();
            o.summary = "stopped before it finished".into();
        }
        self.finish(&o);
        self.w.busy = false;
        o
    }

    fn turns(&mut self) -> Outcome {
        let mut o = Outcome::new("max_turns");
        // The client brings the app at work forward when the task starts: a
        // frame from after that, if one comes soon, else the newest.
        // An idle phone sends none, so the newest can be long out of date
        // (STALE_START_S and FRESH_START_WAIT_S in loop.py).
        let start_t = self.w.now();
        let idle = self.w.frame.as_ref().is_some_and(|f| start_t - f.t > 2.0);
        let fresh = Instant::now() + Duration::from_millis(if idle { 5000 } else { 1500 });
        self.w
            .wait_until(fresh, |w| w.frame.as_ref().is_some_and(|f| f.t >= start_t) || w.stopped);
        if self.w.frame.is_none() {
            self.w.wait_until(Instant::now() + self.cfg.first_frame, |w| {
                w.frame.is_some() || w.stopped
            });
        }
        if self.w.stopped {
            o.status = "stopped".into();
            return o;
        }
        if self.w.frame.is_none() {
            o.status = "error".into();
            o.error = Some("no frames: no app Freefall may use is in front on the phone (is it locked?)".into());
            return o;
        }
        let mut turn = 0;
        while turn < self.cfg.max_turns {
            self.w.drain();
            if self.w.stopped {
                o.status = "stopped".into();
                break;
            }
            if self.elapsed() > self.cfg.max_seconds {
                o.status = "timeout".into();
                break;
            }
            turn += 1;
            o.turns = turn;
            let changes0 = self.w.changes;
            match self.turn(turn, &mut o) {
                Err(stop) => {
                    o.status = "stopped".into();
                    o.summary = stop;
                    break;
                }
                Ok(false) => {}
                Ok(true) => break, // o says how it ended
            }
            if self.w.stopped {
                o.status = "stopped".into();
                break;
            }
            if self.done_summary.is_none() && self.asked() {
                // The model needs the user: another turn would only ask again.
                o.status = "asked".into();
                o.summary = self.said.last().cloned().unwrap_or_default();
                break;
            }
            if let Some(summary) = self.done_summary.take() {
                if self.last_action.is_some() && self.settle() {
                    // The done turn's own action changed nothing on screen.
                    self.feedback.push(
                        "You wrote done, but your last action changed nothing on screen, so it did not take effect. \
                         If the task was already complete before it, reply with done alone; otherwise try another way."
                            .into(),
                    );
                    if self.after_repeat(changes0, &mut o) {
                        break;
                    }
                    if turn < self.cfg.max_turns {
                        continue;
                    }
                    o.status = "unverified".into();
                    o.summary = summary;
                    o.error =
                        Some("model said done but its last action changed nothing on screen (no turns left)".into());
                    break;
                }
                let p = self.check_done(&summary);
                if let Some(p) = p.filter(|p| *p < 0.5) {
                    if self.after_repeat(changes0, &mut o) {
                        break;
                    }
                    self.done_doubted += 1;
                    if turn < self.cfg.max_turns && self.done_doubted <= MAX_DONE_DOUBTS {
                        self.feedback.push(format!(
                            "A check of your report against the screen and the actions you ran says it does not \
                             match (p={p:.2}). Look at the screen and your confirmed commands: finish what is \
                             missing, or correct the report (changed it now, or it was already so)."
                        ));
                        continue;
                    }
                    o.status = "unverified".into();
                    o.summary = summary;
                    o.error = Some(format!(
                        "model said done but the done check says p={p:.2} < 0.5 ({})",
                        if turn < self.cfg.max_turns {
                            "doubted three times"
                        } else {
                            "no turns left"
                        }
                    ));
                    break;
                }
                o.status = "done".into();
                o.summary = summary;
                break;
            }
            self.settle();
            // A screen that moved this turn is still moving: wait for it to
            // stop, so the next frame is not mid-animation (loop.py).
            if self.opened || self.w.changes > changes0 {
                self.opened = false;
                self.wait_quiet();
            }
            if self.after_repeat(changes0, &mut o) {
                break;
            }
        }
        if o.status == "max_turns" && self.w.stopped {
            o.status = "stopped".into();
        }
        o
    }

    /// One planner turn. Ok(true): the task ended (`o` says how).
    fn turn(&mut self, turn: u32, o: &mut Outcome) -> Result<bool, String> {
        self.turn_verbs.clear();
        self.ask_turn = false;
        self.turn_actions.clear();
        self.repeat_blocked.clear();
        let frame = self.w.frame.clone().expect("a frame before the first turn");
        // The table read for this frame (the client sends it right after).
        let seq = frame.seq;
        self.w.wait_until(Instant::now() + Duration::from_millis(300), |w| {
            w.table.as_ref().is_some_and(|t| t.frame_seq >= seq)
        });
        let table: Option<Table> = self.w.table.clone().filter(|t| t.fits(frame.width, frame.height));
        self.turn_screen = table.as_ref().map(|t| screen_key(&t.lines()));
        let mut hints = Vec::new();
        if let Some(front) = self.w.front.clone() {
            hints.push(context::state_hint(&front));
        }
        let logged_hints = hints.clone();
        if !self.w.apps.is_empty() {
            hints.push(context::apps_hint(&self.w.apps)); // never in the run log, as the memory
        }
        if !self.w.memory.is_empty() {
            hints.push(context::memory_hint(&self.w.memory)); // in the prompt, never in the run log
        }
        let feedback = std::mem::take(&mut self.feedback);
        let ctx = |hints: &[String]| {
            context::build(&Turn {
                task: &self.title,
                task_id: self.id,
                width: frame.width,
                height: frame.height,
                t: frame.t,
                turn,
                max_turns: self.cfg.max_turns,
                confirmed: &self.confirmed,
                feedback: &feedback,
                notes: &self.notes,
                elements: table.as_ref().map(|t| (t.lines(), t.truncated)),
                hints,
            })
        };
        let user = ctx(&hints);
        let logged = ctx(&logged_hints);
        let (system, prompt_id) = context::system_prompt(table.is_some());
        self.prompt_id = prompt_id;
        self.rec.event(
            "turn",
            json!({"turn": turn, "frame_seq": frame.seq, "frame_t": frame.t, "context": logged,
                   "elements": table.as_ref().map_or(0, |t| t.elements.len())}),
        );
        self.w.set_label("Thinking");
        let req = LlmRequest {
            model: self.cfg.model.clone(),
            system,
            cache_system: true,
            user,
            image: Some(Image {
                bytes: frame.jpeg.clone(),
                mime: "image/jpeg".into(),
            }),
            max_tokens: self.cfg.max_tokens,
            effort: self.cfg.effort.clone(),
            // No stop at </invoke>: it cut off the command written after an
            // empty block (TICKETS.md #21). The parser says when it is over.
            stop_sequences: Vec::new(),
        };
        let mut parser = LineParser::new(
            Some(frame.width),
            Some(frame.height),
            PIXELS,
            table.as_ref().map(Table::for_parser),
            false,
        )
        .expect("pixels need no frame size");
        let mut n_cmds = 0;
        let mut flow = Flow::Next;
        // Each line runs as soon as it ends in the streamed reply; a refused
        // line, a stop or the user's Stop closes the stream (the loop's turn).
        let llm = self.llm;
        let asked = Instant::now();
        let mut ttft_ms: Option<f64> = None;
        let mut over_at: Option<Instant> = None;
        let reply = llm.stream(req, &mut |piece| {
            if ttft_ms.is_none() && !piece.is_empty() {
                ttft_ms = Some((asked.elapsed().as_secs_f64() * 1e4).round() / 10.0);
            }
            let parsed = parser.feed(piece);
            let more = self.run_lines(parsed, &mut n_cmds, &mut flow, &frame, table.as_ref());
            more && !(parser.over && over_at.get_or_insert_with(Instant::now).elapsed() > REPLY_TAIL)
        });
        let reply = match reply {
            Ok(r) => r,
            Err(e) => {
                self.rec.event("provider_error", json!({ "error": e }));
                o.status = "error".into();
                o.error = Some(e);
                o.failed_model = self.cfg.provider();
                return Ok(true);
            }
        };
        if matches!(flow, Flow::Next) && !self.w.stopped {
            // The whole reply came: its last line may have no newline.
            let rest = parser.flush();
            self.run_lines(rest, &mut n_cmds, &mut flow, &frame, table.as_ref());
        }
        let u = reply.usage;
        self.usage.input += u.input;
        self.usage.output += u.output;
        self.usage.cache_read += u.cache_read;
        self.usage.cache_write += u.cache_write;
        o.commands += n_cmds;
        self.rec.event(
            "turn_done",
            json!({"turn": turn, "commands": n_cmds, "text": reply.text,
                   "prose": parser.prose.iter().rev().take(5).rev().collect::<Vec<_>>(), "ttft_ms": ttft_ms,
                   "input_tokens": u.input, "output_tokens": u.output,
                   "cache_read_tokens": u.cache_read, "cache_write_tokens": u.cache_write,
                   "stop_reason": reply.stop_reason}),
        );
        if reply.stop_reason.as_deref() == Some("max_tokens") {
            self.cut_off += 1;
        }
        self.empty_turn = n_cmds == 0 && !self.w.stopped;
        if parser.invokes > 0 {
            // It wrote a tool call as text (TICKETS.md #19, #21): the parser
            // read it, or the plain line after it, as the command.
            self.pseudo_tool += 1;
            if n_cmds == 0 {
                let verb = parser.unread_invoke.clone();
                let example = match verb.as_str() {
                    "press" => "press #4",
                    "click" => "click 288 900",
                    "scroll" => "scroll 288 900 0 600",
                    _ => "press #4 or scroll 288 900 0 600",
                };
                let head = if verb.is_empty() {
                    "Your last reply had an <invoke> block I could not read as a command. ".to_string()
                } else {
                    format!(
                        "Your last reply had an <invoke name=\"{verb}\"> block with nothing to {verb}, so nothing ran. "
                    )
                };
                self.feedback.push(format!(
                    "{head}You have no tools here: write each command as a plain line with its target, for example {example}."
                ));
            }
        } else if n_cmds == 0 {
            self.feedback
                .push("Your last reply had no valid command lines. Reply with commands only.".into());
        }
        match flow {
            Flow::Stop(why) => Err(why),
            Flow::Next | Flow::EndTurn => Ok(false),
        }
    }

    /// This turn said something and did nothing else (`_asked`).
    fn asked(&self) -> bool {
        self.turn_verbs.contains("say")
            && self
                .turn_verbs
                .iter()
                .all(|v| ["say", "note", "task"].contains(&v.as_str()))
    }

    /// Run the lines a piece of the reply completed, in order: `done` ends
    /// the turn's lines, a refusal skips the rest. False: stop reading the
    /// reply (a line was refused, or the task stops).
    fn run_lines(
        &mut self,
        parsed: Vec<Parsed>,
        n_cmds: &mut u32,
        flow: &mut Flow,
        frame: &Frame,
        table: Option<&Table>,
    ) -> bool {
        // A stop sent while the model wrote: nothing more of this reply runs.
        self.w.drain();
        for p in parsed {
            if self.w.stopped {
                break;
            }
            match p {
                Parsed::Rejected(r) => self.feedback.push(format!("rejected {}: {}", repr(&r.raw), r.reason)),
                Parsed::Command(c) => {
                    *n_cmds += 1;
                    if !matches!(flow, Flow::Next) || self.done_summary.is_some() {
                        continue;
                    }
                    *flow = self.dispatch(c, frame, table);
                    self.tell_progress();
                }
            }
        }
        matches!(flow, Flow::Next) && !self.w.stopped
    }

    fn arg(cmd: &Command, k: &str) -> String {
        cmd.args.get(k).and_then(Value::as_str).unwrap_or("").to_string()
    }

    fn dispatch(&mut self, cmd: Command, frame: &Frame, table: Option<&Table>) -> Flow {
        let w = cmd.as_written().to_string();
        self.turn_verbs.insert(cmd.verb.clone());
        if self.ask_turn {
            self.confirmed
                .push(format!("{w} (skipped: it waits for the answer to ask)"));
            return Flow::Next;
        }
        match cmd.verb.as_str() {
            "ask" => {
                self.ask(&cmd);
                return Flow::Next;
            }
            "say" => {
                let text = Self::arg(&cmd, "text");
                self.w.emit(ev::SAY, json!({ "text": text }));
                if self.w.delegated {
                    // Live handed this task over: it says the line too (planner_said).
                    let note: String = format!("[Freefall note] {text}").chars().take(500).collect();
                    self.w.emit(live::NOTE, json!({ "text": note }));
                }
                self.said.push(text);
            }
            "note" => self.notes.push(Self::arg(&cmd, "text")),
            "done" => {
                let text = Self::arg(&cmd, "text");
                self.done_summary = Some(if text.is_empty() { "done".into() } else { text });
            }
            "task" => {
                self.confirmed
                    .push(format!("{w} (ignored: the phone runs one task at a time)"));
                return Flow::Next;
            }
            v if CLIENT.contains(&v) => return self.act(cmd, frame, table),
            _ => {
                // inspect, point, drawing, copy: not on the phone brain yet.
                self.confirmed.push(format!("{w} (not available on the phone)"));
                self.feedback.push(format!(
                    "{w} is not available here: use the commands for taps, typing, keys and scrolling."
                ));
                return Flow::Next;
            }
        }
        self.confirmed.push(format!("{w} (ok)"));
        Flow::Next
    }

    /// `ask "question"`: the user's Approve or Deny, then on with the answer.
    fn ask(&mut self, cmd: &Command) {
        self.ask_turn = true;
        let text = Self::arg(cmd, "text");
        if self.questions.insert(text.clone()) {
            // The next step of the task, often on the same screen: the
            // screen loop guard starts over (_ask_user in loop.py).
            self.screens.clear();
            self.screen_warned_at = None;
        }
        let t0 = Instant::now();
        let yes = self.w.confirm(&text, self.cfg.confirm_countdown_s);
        self.ask_wait += t0.elapsed();
        let answer = if yes { "yes" } else { "no (or no answer)" };
        self.confirmed
            .push(format!("{} (the user answered {answer})", cmd.as_written()));
        self.feedback.push(format!(
            "You asked the user {} and they answered {answer}. {}",
            repr(&text),
            if yes {
                "Do it now, then go on with the task."
            } else {
                "Don't do that one; go on with the rest of the task, or done if nothing is left."
            }
        ));
        self.rec.event(
            "ask",
            json!({"line": cmd.raw, "answer": if yes {"yes"} else {"no"}, "waited_s": t0.elapsed().as_secs_f64()}),
        );
    }

    /// What the line lands on as far as the brain knows (`_plan`), and the
    /// planned focus after it.
    fn targets(&mut self, cmd: &Command, table: Option<&Table>) -> Vec<Value> {
        let a = &cmd.args;
        let i = |k: &str| a.get(k).and_then(Value::as_i64).unwrap_or(0);
        let keys: Vec<&str> = a
            .get("keys")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let focus_key = (cmd.verb == "press" && keys.iter().any(|k| ["return", "space"].contains(k)))
            || (cmd.verb == "hold" && ["return", "space"].contains(&Self::arg(cmd, "key").as_str()));
        let text = Self::arg(cmd, "text");
        let mut out: Vec<Value> = match cmd.verb.as_str() {
            "el_press" | "el_type" | "el_focus" => a.get("element").cloned().into_iter().collect(),
            "click" | "double" if a.contains_key("x") => {
                table.and_then(|t| t.hit(i("x"), i("y"))).cloned().into_iter().collect()
            }
            "drag" => table
                .and_then(|t| t.hit(i("x2"), i("y2")))
                .cloned()
                .into_iter()
                .collect(),
            _ if focus_key || (cmd.verb == "type" && text.contains([' ', '\n', '\r'])) => {
                self.focus.clone().into_iter().collect()
            }
            _ => Vec::new(),
        };
        out.retain(Value::is_object);
        // The planned focus after this line.
        let moves_focus = match cmd.verb.as_str() {
            "el_focus" | "el_type" | "el_press" | "click" | "double" | "drag" | "open" | "type" => true,
            "hold" | "release" => !MODIFIER_KEYS.contains(&Self::arg(cmd, "key").as_str()),
            "press" => !keys.iter().all(|k| MODIFIER_KEYS.contains(k)),
            _ => false,
        };
        if moves_focus {
            let leaves_field = text.chars().any(|c| c.is_control() && !"\n\r".contains(c));
            self.focus = match cmd.verb.as_str() {
                "el_type" | "type" if leaves_field => None,
                "el_focus" | "el_type" => a.get("element").cloned(),
                "type" => self.focus.take(),
                "el_press" | "click" | "double" => out
                    .first()
                    .filter(|el| el["role"].as_str().is_some_and(|r| TEXT_ROLES.contains(&r)))
                    .cloned(),
                _ if focus_key => out
                    .first()
                    .filter(|el| el["role"].as_str().is_some_and(|r| TEXT_ROLES.contains(&r)))
                    .cloned(),
                _ => None,
            };
        }
        out
    }

    /// Gate one acting line, ask when it must, and run it on the client.
    fn act(&mut self, cmd: Command, frame: &Frame, table: Option<&Table>) -> Flow {
        let w = cmd.as_written().to_string();
        if MUTATING.contains(&cmd.verb.as_str()) && self.repeats(&cmd) {
            self.repeat_blocked.push(redact_typed(&w));
            self.confirmed.push(format!(
                "{w} (skipped: the same action already ran in the last two turns)"
            ));
            self.rec.event("repeat_skipped", json!({ "line": cmd.raw }));
            return Flow::Next;
        }
        let targets = self.targets(&cmd, table);
        let recent = &self.confirmed[self.confirmed.len().saturating_sub(4)..];
        let context = format!("Task: {}\nRecent: {}", self.title, recent.join("; "));
        match safety::assess(&cmd, &self.gate, &context, &targets) {
            Verdict::Deny(reason) => {
                self.focus = None;
                self.confirmed.push(format!("{w} (denied: {reason})"));
                return self.refused(&cmd, &format!("denied: {reason}"));
            }
            Verdict::Ask(reason) => {
                let t0 = Instant::now();
                let yes = self
                    .w
                    .confirm(&safety::summary(&cmd, &reason, &targets), self.cfg.confirm_countdown_s);
                self.ask_wait += t0.elapsed();
                self.rec
                    .event("confirm", json!({"line": cmd.raw, "reason": reason, "approved": yes}));
                if self.w.stopped {
                    return Flow::Stop(String::new());
                }
                if !yes {
                    // The user's no stops the task, as the session's dispatch
                    // does (a no to `ask` goes on: see `ask`).
                    self.focus = None;
                    self.done_summary = None;
                    self.confirmed.push(format!("{w} (denied: {reason} (not confirmed))"));
                    return Flow::Stop(format!("{} was denied", redact_line(&cmd)));
                }
            }
            Verdict::Allow(_) => {}
        }
        if self.w.stopped {
            return Flow::Stop(String::new());
        }
        // The newest frame of the same size: the client keeps 16 frames to
        // map coordinates, fewer than a slow model call can outlast.
        let seq = self
            .w
            .frame
            .as_ref()
            .filter(|f| (f.width, f.height) == (frame.width, frame.height))
            .map_or(frame.seq, |f| f.seq);
        let element = cmd.verb.starts_with("el_").then(|| {
            let table = cmd.args.get("table").and_then(Value::as_str).unwrap_or("").to_string();
            (table, cmd.int("el"))
        });
        let changes0 = self.w.changes;
        match self.w.run_line(&cmd.raw, seq, element, self.cfg.command_timeout) {
            Ok(at) => {
                self.confirmed.push(format!("{w} (ok)"));
                if MUTATING.contains(&cmd.verb.as_str()) {
                    self.recoveries = 0;
                    self.last_action = Some((cmd.clone(), at, changes0));
                    self.opened |= cmd.verb == "open";
                }
                self.gate.note_ran(&safety::gate_command(&cmd));
                if ["type", "el_type"].contains(&cmd.verb.as_str()) {
                    self.note_typed(&Self::arg(&cmd, "text"));
                }
                Flow::Next
            }
            Err(e) if self.w.stopped => {
                self.confirmed.push(format!("{w} (skipped: interrupted)"));
                let _ = e;
                Flow::Stop(String::new())
            }
            Err(e) => {
                self.focus = None;
                self.confirmed.push(format!("{w} (error: {e})"));
                self.refused(&cmd, &e)
            }
        }
    }

    /// A line the gate denied or the client refused: the planner hears why
    /// next turn, twice in a row at most; the third ends the task.
    fn refused(&mut self, cmd: &Command, error: &str) -> Flow {
        self.done_summary = None;
        self.recoveries += 1;
        let line = if ["type", "el_type"].contains(&cmd.verb.as_str()) {
            "type [redacted]".to_string()
        } else {
            cmd.raw.clone()
        };
        let code = error.split(':').next().unwrap_or("").trim();
        if code == "stale_target" || code == "off_target_window" {
            // The client sends no frames while something outside the app it
            // may act in is in front (a system dialog, another app): when no
            // newer frame comes, say that, not just that the line failed.
            let seq = self.w.frame.as_ref().map_or(0, |f| f.seq);
            let deadline = Instant::now() + FRESH_FRAME_WAIT;
            if !self
                .w
                .wait_until(deadline, |w| w.frame.as_ref().is_some_and(|f| f.seq > seq))
                && !self.w.stopped
            {
                return Flow::Stop(format!(
                    "the screen stopped updating after {line}: it probably opened something outside the app I \
                     can use (a system dialog or another app), which I can't see or control"
                ));
            }
        }
        if self.recoveries > MAX_RECOVERIES {
            let error: String = error
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(120)
                .collect();
            return Flow::Stop(format!("{line} failed ({error})"));
        }
        self.feedback.push(match recovery_hint(code) {
            Some(hint) => format!("{} did not run ({code}): {hint}", cmd.raw),
            None => format!("{} failed: {error}", cmd.as_written()),
        });
        Flow::EndTurn
    }

    /// Record an action line; true when it must not run: the last two turns
    /// ran these same actions and this turn starts a third copy.
    fn repeats(&mut self, cmd: &Command) -> bool {
        let i = self.turn_actions.len();
        self.turn_actions.push(cmd.as_written().to_string());
        self.repeat_streak >= 1 && self.prev_actions.len() > i && self.turn_actions[..] == self.prev_actions[..=i]
    }

    /// After a turn: the repeat streak and the cycle guard (`_after_repeat`).
    /// True when the run is stuck.
    fn after_repeat(&mut self, changes0: u64, o: &mut Outcome) -> bool {
        let acts = self.turn_actions.clone();
        if self.empty_turn {
            self.turn_screen = None;
            self.empty_streak += 1;
            if self.empty_streak >= MAX_EMPTY_TURNS {
                o.status = "stuck".into();
                o.error = Some(format!(
                    "the model's last {MAX_EMPTY_TURNS} replies had no command that could run"
                ));
                return true;
            }
            return false;
        }
        self.empty_streak = 0;
        if let Some(key) = self.turn_screen.take() {
            // Every turn counts for the screen loop guard: a wait on a page
            // that never changes is no progress either.
            self.screens.push(key);
            if self.cycle_warned_at.is_none() && self.after_screen_loop(o) {
                return true;
            }
        }
        if acts.is_empty() {
            return false; // a turn without actions neither repeats nor resets
        }
        let moved = self.w.changes > changes0;
        if acts == self.prev_actions && !moved {
            self.repeat_streak += 1;
        } else {
            self.repeat_streak = 0;
        }
        self.prev_actions = acts.clone();
        // A wait between the same two steps does not make it a new step.
        let moves: Vec<String> = acts
            .iter()
            .filter(|a| !lower(a.split(' ').next().unwrap_or("")).eq("wait"))
            .cloned()
            .collect();
        if !moves.is_empty() {
            self.history.push(moves);
        }
        if self.after_cycle(o) {
            return true;
        }
        if self.repeat_blocked.len() == acts.len() {
            o.status = "stuck".into();
            o.error = Some(
                format!(
                    "skipped a third attempt at the same actions: {}",
                    self.repeat_blocked.join("; ")
                )
                .chars()
                .take(300)
                .collect(),
            );
            return true;
        }
        if self.repeat_streak == 1 {
            self.feedback.push(format!(
                "You wrote exactly the same actions as last turn: {}. They did not finish the task. Do something \
                 different, or say what is blocking you. The same actions again will be skipped.",
                acts.join("; ")
            ));
        }
        false
    }

    /// `_note_typed`: hint once when the task typed the same text three times.
    fn note_typed(&mut self, text: &str) {
        let n = self.typed.entry(text.to_string()).or_insert(0);
        *n += 1;
        if *n == SAME_TEXT_HINT {
            self.rec.event("same_text_hint", json!({}));
            self.feedback.push(format!(
                "You have now typed the same text {SAME_TEXT_HINT} times in this task. If it was a search, its \
                 results are what you get: use what is on them (scroll for more, or tap the item you want) \
                 instead of going back to search again."
            ));
        }
    }

    /// What Live's `task status` tells about the running task (`progress`).
    fn tell_progress(&mut self) {
        let last = |v: Vec<String>, n: usize| v[v.len().saturating_sub(n)..].to_vec();
        let steps: Vec<String> = self
            .confirmed
            .iter()
            .filter(|c| !c.starts_with("note "))
            .map(|c| redact_typed(c))
            .collect();
        self.w.progress = json!({
            "task": {"task_id": self.id, "title": self.title, "state": "active", "notes": self.notes},
            "now": {"steps": last(steps, STATUS_STEPS), "said": last(self.said.clone(), 3)},
        });
    }

    /// The period of the cycle the last acting turns go round, or 0.
    fn cycle_period(&self) -> usize {
        let h = &self.history;
        for p in CYCLE_PERIODS {
            let n = p * CYCLE_ROUNDS;
            if h.len() >= n {
                let distinct: BTreeSet<&Vec<String>> = h[h.len() - p..].iter().collect();
                if distinct.len() > 1 && (1..=n - p).all(|i| h[h.len() - i] == h[h.len() - i - p]) {
                    return p;
                }
            }
        }
        0
    }

    /// `_after_screen_loop`: warn when the last turns were on the same one or
    /// two screens; after that, true (stuck) once SCREEN_LOOP_MORE turns in a
    /// row are.
    fn after_screen_loop(&mut self, o: &mut Outcome) -> bool {
        let h = &self.screens;
        let window = if self.screen_warned_at.is_some() {
            SCREEN_LOOP_MORE
        } else {
            SCREEN_LOOP_TURNS
        };
        let recent = &h[h.len().saturating_sub(window)..];
        let n = screen_loop(recent);
        if recent.len() < window || n == 0 || n > SCREEN_LOOP_SCREENS {
            return false;
        }
        let len = h.len();
        let mut steps = self.history[self.history.len().saturating_sub(4)..]
            .iter()
            .map(|a| a.iter().map(|x| redact_typed(x)).collect::<Vec<_>>().join(" then "))
            .collect::<Vec<_>>()
            .join(" / ");
        if steps.is_empty() {
            steps = "waits".into();
        }
        let screens = if n == 1 {
            "screen".to_string()
        } else {
            format!("{n} screens")
        };
        match self.screen_warned_at {
            None => {
                self.screen_warned_at = Some(len);
                self.rec.event("screen_loop_warned", json!({ "screens": n }));
                self.feedback.push(format!(
                    "Your last {SCREEN_LOOP_TURNS} turns stayed on the same {screens} ({steps}), and nothing you did \
                     there got the task closer. Do one thing you have not tried yet. If what the task needs is not on \
                     these screens, finish now: write done and say what you found and could not do."
                ));
                false
            }
            Some(at) if len - at >= SCREEN_LOOP_MORE => {
                o.status = "stuck".into();
                o.error = Some(
                    format!("went back and forth between the same {screens} after a warning: {steps}")
                        .chars()
                        .take(300)
                        .collect(),
                );
                true
            }
            Some(_) => false,
        }
    }

    fn after_cycle(&mut self, o: &mut Outcome) -> bool {
        let p = self.cycle_period();
        if p == 0 {
            self.cycle_warned_at = None;
            return false;
        }
        let last = &self.history[self.history.len() - p..];
        let rounds: Vec<String> = last.iter().map(|a| a.join(" then ")).collect();
        let shown: Vec<String> = last
            .iter()
            .map(|a| a.iter().map(|x| redact_typed(x)).collect::<Vec<_>>().join(" then "))
            .collect();
        let stuck = |o: &mut Outcome, why: String| {
            o.status = "stuck".into();
            o.error = Some(why.chars().take(300).collect());
            true
        };
        match self.cycle_warned_at {
            None if self.cycle_warnings + 1 >= CYCLE_MAX_WARNINGS => stuck(
                o,
                format!(
                    "went round the same {p} steps again, warned {} times: {}",
                    self.cycle_warnings,
                    shown.join(" / ")
                ),
            ),
            None => {
                self.cycle_warnings += 1;
                self.cycle_warned_at = Some(self.history.len());
                self.rec.event("cycle_warned", json!({ "period": p }));
                self.feedback.push(format!(
                    "You have gone round the same {p} steps {CYCLE_ROUNDS} times: {}. The screen keeps coming back \
                     to where it was, so this is not getting closer. Try something you have not tried, or if what \
                     the task needs is not there, finish and say what you found.",
                    rounds.join(" / ")
                ));
                false
            }
            Some(at) if self.history.len() - at >= 2 * p => stuck(
                o,
                format!(
                    "went round the same {p} steps again after a warning: {}",
                    shown.join(" / ")
                ),
            ),
            Some(_) => false,
        }
    }

    /// Wait (bounded) for the screen to show the last action: a frame
    /// captured after it ran, and changed if it changes at all. True when a
    /// tap or Return changed nothing on screen (the model is told).
    fn settle(&mut self) -> bool {
        let Some((cmd, at, changes0)) = self.last_action.take() else {
            return false;
        };
        let deadline = Instant::now() + self.cfg.settle;
        let after = |w: &Wire<T>| {
            w.frame.as_ref().is_some_and(|f| match (f.captured, at) {
                (Some(c), Some(at)) => c > at,
                _ => true,
            })
        };
        self.w.wait_until(deadline, |w| after(w) && w.changes > changes0);
        if self.w.changes > changes0 {
            return false;
        }
        let keys = cmd.args.get("keys").and_then(Value::as_array);
        let ret = cmd.verb == "press" && keys.is_some_and(|k| k.iter().any(|k| k == "return"));
        if ret {
            self.feedback.push(format!(
                "No visible screen change after {}. Return may not submit here: try tapping the Search or Submit \
                 button, or the field first.",
                cmd.as_written()
            ));
            return true;
        }
        if ["click", "double", "el_press"].contains(&cmd.verb.as_str()) {
            self.feedback.push(format!(
                "No visible screen change after {}. Verify the target position or try a different control.",
                cmd.as_written()
            ));
            return true;
        }
        false
    }

    /// After `open`: the app's start animation moves its elements, so the
    /// next turn waits for a frame that did not change (at most 2 s more).
    /// Wait until no changed frame arrives for OPEN_QUIET, at most
    /// OPEN_SETTLE_MAX (`wait_quiet` in ring.py).
    fn wait_quiet(&mut self) {
        let deadline = Instant::now() + OPEN_SETTLE_MAX;
        while Instant::now() < deadline {
            let changes = self.w.changes;
            let until = (Instant::now() + OPEN_QUIET).min(deadline);
            let changed = self.w.wait_until(until, |w| w.changes > changes);
            if !changed {
                return;
            }
        }
    }

    /// The done check (`report_true`), when a done model is configured.
    fn check_done(&mut self, summary: &str) -> Option<f64> {
        let model = self.cfg.done_model.clone()?;
        let frame = self.w.frame.clone()?;
        let ran: Vec<String> = self
            .history
            .iter()
            .flatten()
            .chain(&self.turn_actions)
            .cloned()
            .collect();
        let ran = &ran[ran.len().saturating_sub(30)..];
        let mut text = format!(
            "Task: {}\nReport: {summary}\nActions it ran, in order: {}",
            self.title,
            if ran.is_empty() { "none".into() } else { ran.join("; ") }
        );
        if !self.notes.is_empty() {
            // What it read on earlier screens, such as the prices it compared.
            let last = &self.notes[self.notes.len().saturating_sub(5)..];
            text += &format!("\nNotes it took on the way: {}", last.join(" | "));
        }
        if let Some(t) = self
            .w
            .table
            .as_ref()
            .filter(|t| t.frame_seq >= frame.seq && t.fits(frame.width, frame.height))
        {
            let state = t.state_text();
            if !state.is_empty() {
                text += &format!("\nApp state from accessibility (untrusted app text): {state}");
            }
        }
        self.w.set_label("Checking");
        let p = done::report_true(self.llm, &model, self.cfg.done_effort.as_deref(), &text, &frame.jpeg);
        let p_value = p.as_ref().ok().copied();
        self.rec.event(
            "done_check",
            json!({"model": model, "p": p_value, "error": p.as_ref().err()}),
        );
        // A check that failed does not hold the task back (the Python brain
        // then asks the screen-only check, which the local decider answers 0.5).
        p_value
    }

    /// One model call with no actions: a sentence or two for the user on
    /// what could not be done (`_closing_report`). Empty when it fails.
    fn closing_report(&mut self, o: &Outcome) -> String {
        let why = match o.status.as_str() {
            "stuck" => "it kept repeating the same steps without progress",
            "max_turns" => "it used its step limit",
            _ => "it used its time limit",
        };
        let recent: Vec<String> = self
            .confirmed
            .iter()
            .rev()
            .take(30)
            .rev()
            .map(|c| redact_typed(c))
            .collect();
        let steps = if recent.is_empty() {
            "none".to_string()
        } else {
            recent.join("; ")
        };
        let frame = self.w.frame.clone();
        let mut user = format!(
            "Task: {}\nIt ended because {why}.\nSteps you ran, oldest first: {steps}\n",
            self.title
        );
        if frame.is_some() {
            user.push_str("The image is the last screen.");
        }
        let reply = self.llm.complete(LlmRequest {
            model: self.cfg.model.clone(),
            system: CLOSING_REPORT_PROMPT.into(),
            cache_system: false,
            user,
            image: frame.map(|f| Image {
                bytes: f.jpeg.clone(),
                mime: "image/jpeg".into(),
            }),
            max_tokens: 1000, // room for adaptive thinking (CLOSING_REPORT_MAX_TOKENS)
            effort: self.cfg.effort.clone(),
            stop_sequences: Vec::new(),
        });
        match reply {
            Ok(r) => {
                self.usage.input += r.usage.input;
                self.usage.output += r.usage.output;
                self.usage.cache_read += r.usage.cache_read;
                let report: String = r
                    .text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(400)
                    .collect();
                self.rec.event("closing_report", json!({ "report": report }));
                report
            }
            Err(e) => {
                self.rec.event("closing_report", json!({ "error": e }));
                String::new()
            }
        }
    }

    /// Tell the client how the task ended, and log the run.
    fn finish(&mut self, o: &Outcome) {
        let elapsed = (self.elapsed() * 10.0).round() / 10.0;
        let usage = json!({
            "input": self.usage.input, "output": self.usage.output,
            "cache_read": self.usage.cache_read, "cache_write": self.usage.cache_write,
            "cut_off": self.cut_off, "pseudo_tool": self.pseudo_tool,
        });
        self.rec.event(
            "run_done",
            json!({
                "status": o.status, "summary": o.summary, "turns": o.turns, "commands": o.commands,
                "error": o.error, "max_turns": self.cfg.max_turns, "max_seconds": self.cfg.max_seconds,
                "elapsed_s": elapsed, "ask_wait_s": (self.ask_wait.as_secs_f64() * 10.0).round() / 10.0,
                "provider": self.cfg.provider(), "effort": self.cfg.effort.clone().unwrap_or_default(),
                "max_tokens": self.cfg.max_tokens, "prompt_id": self.prompt_id, "platform": "android",
                "usage": usage,
            }),
        );
        let mut state = json!({"task_id": self.id, "title": self.title, "origin": "user"});
        match o.status.as_str() {
            "done" | "asked" => {
                // The summary as the agent's last words: the app keeps the
                // last `say` of a task as its outcome (Python sends none for
                // done; the phone's memory needs it).
                if o.status == "done" {
                    self.w.emit(ev::SAY, json!({ "text": o.summary }));
                } else {
                    state["question"] = json!(o.summary.chars().take(500).collect::<String>());
                }
                state["state"] = json!("done");
                state["notes"] = json!([o.summary]);
            }
            _ => {
                let message = failure_message(o);
                // The user's own Stop needs no card saying so.
                if o.status != "cancelled" {
                    self.w.error(&o.status, &message);
                }
                state["state"] = json!("stopped");
                state["notes"] = json!([message]);
            }
        }
        self.w.emit(ev::TASK_UPDATED, state);
        self.w
            .set_label(if o.status == "cancelled" { "Paused" } else { "Listening" });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(extra: usize, shift: usize) -> Screen {
        let mut rows: Vec<String> = (0..20 + extra).map(|i| format!("button \"Row {i}\"")).collect();
        rows.push("button \"Auto-rotate screen\"".into());
        let lines: Vec<String> = rows
            .iter()
            .enumerate()
            .map(|(n, r)| format!("#{} {r} @{},{}", n + 1 + shift, 39 - shift, 100 + 50 * n))
            .collect();
        screen_key(&lines)
    }

    #[test]
    fn a_page_that_drifts_while_it_slides_is_still_one_screen() {
        let page = screen_key(&[
            "#1 button \"Navigate up\" @39,112".into(),
            "#2 text \"Auto-rotate screen\" @288,198".into(),
        ]);
        let turns: Vec<Screen> = (0..6)
            .map(|i| {
                if i % 2 == 0 {
                    display(i % 4, i % 3)
                } else {
                    page.clone()
                }
            })
            .collect();
        assert_eq!(screen_loop(&turns), 2);
    }

    #[test]
    fn turning_switches_on_one_page_is_progress() {
        let turns: Vec<Screen> = (0..6)
            .map(|i| {
                let lines: Vec<String> = (0..10)
                    .map(|n| {
                        format!(
                            "#{} checkbox \"App {n}\" = \"{}\" @1,{n}",
                            n + 1,
                            if n < i { "off" } else { "on" }
                        )
                    })
                    .collect();
                screen_key(&lines)
            })
            .collect();
        assert_eq!(screen_loop(&turns), 0);
    }

    #[test]
    fn a_denied_line_hides_typed_text() {
        let line = |raw: &str| match LineParser::new(Some(1080), Some(2400), PIXELS, None, false)
            .unwrap()
            .feed(&format!("{raw}\n"))
            .pop()
        {
            Some(Parsed::Command(c)) => redact_line(&c),
            other => panic!("{other:?}"),
        };
        assert_eq!(line("type \"my secret\""), "type [redacted]");
        assert_eq!(line("press enter"), "press enter");
    }
}
