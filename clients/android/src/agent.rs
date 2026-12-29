//! One session with the brain on a worker thread: the core's `Client` with
//! the Android backends, a frame and element table each second while the
//! bound app is in front, the user's requests, Live mode with the microphone
//! (or a recorded request, on the emulator), and the Stop control.

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use freefall_client_core::privacy::CaptureScope;
use freefall_client_core::protocol::brain::Speaker;
use freefall_client_core::protocol::{BrainEvent, Mode};
use freefall_client_core::safety::ConfirmPolicy;
use freefall_client_core::transport::{Transport, WsTransport, mem_pair};
use freefall_client_core::{Client, ClientConfig};

use crate::backends::{self, Reach, Shared};
use crate::claude::Claude;
use crate::gemini::Gemini;
use freefall_phone_brain::live::LiveConnect;
use std::sync::Arc;
use crate::memory::Memory;
use crate::update;
use crate::voice::{self, Player};

/// This app, as ferrotwin.toml names it.
pub const APP_ID: &str = "dev.freefall.android";

pub const CLIENT_NAME: &str = concat!("freefall-android/", env!("CARGO_PKG_VERSION"));

/// `brain` that runs the brain on the phone itself (TICKETS.md #12): no
/// devbox, the model is called from here with `anthropic_key`.
pub const PHONE_BRAIN: &str = "phone";

#[derive(Clone)]
pub struct Settings {
    /// The brain's WebSocket URL, or [`PHONE_BRAIN`].
    pub brain: String,
    /// One app (its package) or the whole phone, and the name the brain
    /// sees for it.
    pub reach: Reach,
    pub label: String,
    pub mode: Mode,
    /// `live.start` provider; None: the brain's `live_provider`.
    pub live_provider: Option<String>,
    /// Live answers aloud (`live.start` speak); off: transcripts only.
    pub speak: bool,
    /// The brain's session token (`freefall serve --token-file`): needed for
    /// a brain at a Tailscale address. Never shown or logged.
    pub token: Option<String>,
    /// The Anthropic API key the brain on the phone calls its model with
    /// (freefall.json `anthropic_key`). Never shown or logged.
    pub anthropic_key: Option<String>,
    /// The Gemini API key Live calls Gemini Live with when the brain is on
    /// the phone (freefall.json `gemini_key`). Never shown or logged.
    pub gemini_key: Option<String>,
    /// Bring the bound app forward when the session starts. Off for Live: the
    /// microphone must start while Freefall is on screen (Android refuses it
    /// from the background), and the user stays there until a task starts.
    pub open_app: bool,
    /// An app update cut off the session before this one: Live was on (true)
    /// or off. It keeps trying to connect, as after a lost connection.
    pub after_update: Option<bool>,
    /// Emulator test suites only (freefall.json "auto_answer"): answer every
    /// Approve/Deny at once instead of waiting for a tap. Yes approves all;
    /// no denies the model's questions and approves the gate's line checks.
    pub auto_answer: Option<bool>,
}

/// Settings in a log line: the token and the key never are.
impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hidden = |v: &Option<String>| if v.is_some() { "[hidden]" } else { "none" };
        f.debug_struct("Settings")
            .field("brain", &self.brain)
            .field("reach", &self.reach)
            .field("label", &self.label)
            .field("mode", &self.mode)
            .field("live_provider", &self.live_provider)
            .field("speak", &self.speak)
            .field("token", &hidden(&self.token))
            .field("anthropic_key", &hidden(&self.anthropic_key))
            .field("gemini_key", &hidden(&self.gemini_key))
            .field("open_app", &self.open_app)
            .field("after_update", &self.after_update)
            .field("auto_answer", &self.auto_answer)
            .finish()
    }
}

/// What the UI sends the session.
#[derive(Debug)]
pub enum Cmd {
    Text(String),
    LiveStart,
    LiveStop,
    /// PCM16 24 kHz mono.
    Audio(Vec<i16>),
    /// The user's Stop: Esc twice on a phone. The session then ends.
    Stop,
    /// Forget the phone's memory, and the brain's follow-up context.
    ClearMemory,
    Quit,
}

/// What the session tells the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    Status(String),
    Log(String),
    Live(bool),
    /// A task is running (true) or none is (false).
    Busy(bool),
    /// The agent asked the user something (text mode): shown above the reply box.
    Asked(String),
    /// A task ended without finishing (out of steps or time, a failure):
    /// shown in a card that says so, not only in the log.
    Stopped(String),
    Ended(String),
}

pub struct Handle {
    pub cmds: Sender<Cmd>,
    pub confirms: Sender<bool>,
}

pub fn spawn(settings: Settings, ui: impl Fn(Update) + Send + 'static) -> Handle {
    let (cmds, cmd_rx) = mpsc::channel();
    let (confirms, confirm_rx) = mpsc::channel();
    thread::spawn(move || {
        start_log_file();
        if settings.after_update.is_some() {
            say(&ui, "the app was updated: connecting again".into());
        }
        let reason = keep_connected(&settings, &cmd_rx, &confirm_rx, &ui);
        update::clear();
        log::info!("freefall: {reason}");
        log_to_file(&reason);
        ui(Update::Live(false));
        ui(Update::Ended(reason));
    });
    Handle { cmds, confirms }
}

/// Waits between reconnects after the brain goes away: then every 30 s.
const RECONNECT_WAITS: [u64; 5] = [1, 2, 5, 10, 30];

/// Runs sessions until the user ends one. A session that was up and then lost
/// its brain (a restart, a network drop) is reconnected with the same
/// settings; memory goes again on connect. A first connect that fails ends,
/// so a wrong address is said at once. Returns why it ended.
fn keep_connected(s: &Settings, cmds: &Receiver<Cmd>, confirms: &Receiver<bool>, ui: &impl Fn(Update)) -> String {
    let mut ever_connected = s.after_update.is_some();
    let mut tries = 0usize;
    let mut text: Option<String> = None;
    let mut carry = Carry {
        live: s.after_update == Some(true),
        ..Carry::default()
    };
    loop {
        if ever_connected {
            update::note(carry.live);
        }
        let mut connected = false;
        let result = run(s, cmds, confirms, ui, &mut connected, text.take(), &mut carry);
        ever_connected |= connected;
        let e = match result {
            Ok(()) => return "Session ended. Connect to start again.".to_string(),
            Err(e) if !ever_connected => return format!("session ended: {e}"),
            Err(e) => e,
        };
        if connected {
            tries = 0;
        }
        let wait = RECONNECT_WAITS[tries.min(RECONNECT_WAITS.len() - 1)];
        tries += 1;
        say(ui, format!("session lost: {e}; reconnecting in {wait} s"));
        if connected {
            // Lost again before the task went on: it counts from the first time.
            carry.lost.get_or_insert_with(SystemTime::now);
        }
        if let Some(t) = &carry.task {
            say(ui, format!("to resume after reconnecting: {t}"));
        }
        ui(Update::Busy(false));
        // Live stays on through a reconnect: the microphone keeps running (it
        // can't start again from behind another app) and Live starts again
        // on the new session. What is said meanwhile is lost.
        ui(Update::Status(format!("Reconnecting to {} in {wait} s…", s.brain)));
        // A request typed meanwhile reconnects at once and goes when connected.
        let until = Instant::now() + Duration::from_secs(wait);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match cmds.recv_timeout(left) {
                Ok(Cmd::Text(t)) => {
                    text = Some(t);
                    break;
                }
                Ok(Cmd::Stop | Cmd::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return "Session ended. Connect to start again.".to_string()
                }
                Ok(Cmd::LiveStop) => {
                    carry.live = false;
                    ui(Update::Live(false));
                }
                Ok(_) => {} // the microphone's audio, with nowhere to go yet
                Err(mpsc::RecvTimeoutError::Timeout) => break,
            }
        }
    }
}

/// What a lost connection hands to the next one.
#[derive(Default)]
struct Carry {
    /// Live was on: it starts again once reconnected.
    live: bool,
    /// The task active when it was lost (the brain cancels it when the
    /// socket closes): sent again, so the work goes on.
    task: Option<String>,
    /// When it was lost, until the task goes on or is given up. The clock, not
    /// `Instant`: that one stands still while the phone sleeps.
    lost: Option<SystemTime>,
}

/// Longer than this since the connection was lost and the cut-off task is not
/// taken up again: the user has moved on, and the phone must not start acting
/// by itself. Long enough to walk from a car into the house's Wi-Fi.
const RESUME_WITHIN: Duration = Duration::from_secs(300);

/// What becomes of a cut-off task now.
#[derive(Debug, PartialEq)]
enum CutOff {
    GoOn,
    /// The phone is locked: a task there can only fail, for want of a screen.
    WaitForUnlock,
    GiveUp,
}

fn cut_off_task(gone: Duration, unlocked: bool) -> CutOff {
    match (gone <= RESUME_WITHIN, unlocked) {
        (false, _) => CutOff::GiveUp,
        (true, true) => CutOff::GoOn,
        (true, false) => CutOff::WaitForUnlock,
    }
}

/// How long the screen is still sent after a request, after Live was asked to
/// start and after a task's last news, with no task active and Live off.
const AWAKE: Duration = Duration::from_secs(10);

impl Carry {
    /// How long ago the connection was lost.
    fn gone(&self) -> Duration {
        self.lost.and_then(|t| t.elapsed().ok()).unwrap_or_default()
    }
}

/// A task cut off by a lost connection, as the brain gets it again.
fn resumed(title: &str) -> String {
    if title.ends_with(RESUMED_NOTE) {
        return title.to_string(); // cut off again
    }
    format!("{title} {RESUMED_NOTE}")
}

const RESUMED_NOTE: &str =
    "(The connection dropped while you were doing this. Check the screen for what is already done, then finish it.)";

/// The app a session works in: the bound one, or with the whole phone the
/// one last seen in front.
fn work_app(shared: &Shared) -> Option<String> {
    match &shared.reach {
        Reach::App(p) => Some(p.clone()),
        Reach::Phone => shared.last.borrow().clone(),
    }
}

fn mode_name(m: Mode) -> &'static str {
    m.as_str()
}

fn run(
    s: &Settings,
    cmds: &Receiver<Cmd>,
    confirms: &Receiver<bool>,
    ui: &impl Fn(Update),
    connected: &mut bool,
    text: Option<String>,
    carry: &mut Carry,
) -> Result<(), String> {
    let (b, shared) = backends::backends(&s.reach);
    let mut cfg = ClientConfig::new(CLIENT_NAME);
    cfg.mode = s.mode;
    cfg.drive_consent = s.mode == Mode::Drive; // the user picked Drive in the app
    cfg.live = true;
    // With the whole phone, the models get the names of its apps: speech heard
    // a little wrong still finds the app that was meant.
    if matches!(s.reach, Reach::Phone) {
        cfg.apps = backends::app_names(ferrotwin_apps::launcher_apps().into_iter().map(|a| (a.package_name, a.label)));
    }
    // Confirmations wait for Approve or Deny while the session keeps pumping.
    cfg.confirm = ConfirmPolicy::Ask;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: shared.binding,
        name: s.label.clone(),
    };
    if s.brain == PHONE_BRAIN {
        let key = s
            .anthropic_key
            .clone()
            .filter(|k| !k.trim().is_empty())
            .ok_or("the brain on the phone needs \"anthropic_key\" in freefall.json")?;
        ui(Update::Status("Starting the brain on the phone".into()));
        let (client_end, brain_end) = mem_pair();
        let brain_cfg = freefall_phone_brain::Config {
            runs_dir: Some(ferrotwin::platform::data_dir().join("runs")),
            ..Default::default()
        };
        // Live: Gemini Live hears the user and hands requests to this brain.
        let live = s
            .gemini_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(|k| Arc::new(Gemini::new(k.to_string())) as Arc<dyn LiveConnect>);
        // Not joined: it ends when this session's end of the pair is dropped,
        // after a model call in flight returns.
        freefall_phone_brain::spawn_with_live(brain_end, Claude::new(key.trim().to_string()), brain_cfg, live);
        let c = Client::new(cfg, client_end, b);
        return session(c, shared, s, cmds, confirms, ui, connected, text, carry);
    }
    ui(Update::Status(format!("Connecting to {}", s.brain)));
    let t = WsTransport::connect_with_token(&s.brain, s.token.as_deref(), Duration::from_secs(5))?;
    session(Client::new(cfg, t, b), shared, s, cmds, confirms, ui, connected, text, carry)
}

/// One session on `c`, over the network or with the brain on the phone.
#[allow(clippy::too_many_arguments)]
fn session<T: Transport>(
    mut c: Client<T>,
    shared: Shared,
    s: &Settings,
    cmds: &Receiver<Cmd>,
    confirms: &Receiver<bool>,
    ui: &impl Fn(Update),
    connected: &mut bool,
    text: Option<String>,
    carry: &mut Carry,
) -> Result<(), String> {
    let created = c.start(Duration::from_secs(5))?;
    *connected = true;
    // What the user was doing before this connection (or this app update).
    let mut mem = Memory::load(&Memory::file());
    c.set_memory(&mem.context())?;
    // Where each active task's say lines start: its outcome is the last.
    let mut said_from = std::collections::HashMap::new();
    say(
        ui,
        format!(
            "session {} with {} ({})",
            created.session,
            created.brain,
            created.provider.unwrap_or_default()
        ),
    );
    ui(Update::Status(format!(
        "Connected, {} on {}",
        mode_name(s.mode),
        s.label
    )));
    // The bound app comes to the front; frames start once it is there.
    if s.open_app {
        bring_forward(ui, &shared);
    }
    if carry.live {
        say(ui, "live: on again after reconnecting".into());
        c.live_start(s.live_provider.as_deref(), s.speak)?;
    }
    // Typed while reconnecting: it replaces a cut-off task, as the brain runs
    // one at a time.
    if let Some(text) = text {
        if let Some(title) = carry.task.take() {
            say(ui, format!("not resumed: {title}"));
        }
        say(ui, format!("you: {text}"));
        c.send_text(&text)?;
    }
    // Cut off by the lost connection: the loop below takes it up again.
    let mut cut_off = carry.task.is_some();
    if !cut_off {
        carry.lost = None;
    }
    let mut unlock_logged = false;
    let mut last_frame = Instant::now() - Duration::from_secs(5);
    // With nothing to do the screen stays on the phone: no frames, no
    // element tables. A request opens the window before its task is active.
    let mut awake_until = Instant::now() + AWAKE;
    let mut watching = true;
    let mut shown_results = 0;
    let mut shown_said = 0;
    let mut sent_frames = 0u32;
    let mut no_frame_logged = false;
    // The tasks the brain says are active now.
    let mut running = std::collections::HashSet::new();
    // The one a lost connection would cut off (its title is in `carry`).
    let mut active: Option<String> = None;
    // Gemini sends what it hears as growing partials and may never mark one
    // final: the latest is logged once, when it is final or the agent answers.
    let mut heard = String::new();
    // Live is on: its questions are spoken and answered by voice.
    let mut live_on = false;
    // An open confirmation: until when it waits for the user (then it is denied).
    let mut asking: Option<Instant> = None;
    // Live's voice, opened with the first reply; samples played at the last
    // check, to log each reply's length once it has played.
    let mut player: Option<Player> = None;
    let mut played_at = 0u64;
    let mut reply_from = 0u64;
    let mut voice_tick = Instant::now();
    // The app in front, as last told to the brain (its notes for that app).
    let mut front: Option<String> = None;
    let mut front_tick = Instant::now() - Duration::from_secs(5);
    let mut note_tick = Instant::now() - update::EVERY;
    loop {
        if note_tick.elapsed() >= update::EVERY {
            note_tick = Instant::now();
            update::note(carry.live);
        }
        if front_tick.elapsed() >= Duration::from_secs(1) {
            front_tick = Instant::now();
            let now = shared.front_label();
            if now != front {
                say(ui, format!("in front: {}", now.as_deref().unwrap_or("no app Freefall may use")));
                c.send_front(now.clone())?;
                front = now;
            }
            if let Some(title) = carry.task.clone().filter(|_| cut_off) {
                let gone = carry.gone();
                match cut_off_task(gone, backends::unlocked()) {
                    CutOff::GoOn => {
                        cut_off = false;
                        carry.lost = None;
                        say(ui, format!("resuming after {} s: {title}", gone.as_secs()));
                        // Its app first: the brain waits only so long for a screen.
                        bring_forward(ui, &shared);
                        awake_until = Instant::now() + AWAKE;
                        c.send_text(&resumed(&title))?; // `carry` keeps it: it can be cut off again
                    }
                    CutOff::WaitForUnlock if !unlock_logged => {
                        unlock_logged = true;
                        say(ui, format!("the phone is locked; once it is unlocked this goes on: {title}"));
                    }
                    CutOff::WaitForUnlock => {}
                    CutOff::GiveUp => {
                        cut_off = false;
                        carry.lost = None;
                        carry.task = None;
                        say(ui, format!("not resumed after {} s: {title}", gone.as_secs()));
                        ui(Update::Stopped(format!("The connection was lost and this didn't finish: {title}")));
                        if let Err(err) = ferrotwin_apps::launch(APP_ID) {
                            say(ui, format!("could not come forward: {err:?}"));
                        }
                    }
                }
            }
        }
        if let Some(until) = asking {
            let answer = match confirms.try_recv() {
                Ok(a) => Some(a),
                Err(mpsc::TryRecvError::Empty) if Instant::now() >= until => Some(false),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(false),
            };
            if let Some(approved) = answer {
                asking = None;
                crate::show_confirm("");
                say(ui, format!("confirm answered {approved}"));
                c.answer_confirm(approved)?;
            }
        }
        loop {
            match cmds.try_recv() {
                Ok(Cmd::Text(text)) => {
                    awake_until = Instant::now() + AWAKE;
                    say(ui, format!("you: {text}"));
                    if std::mem::take(&mut cut_off) {
                        carry.lost = None;
                        if let Some(title) = carry.task.take() {
                            say(ui, format!("not resumed: {title}"));
                        }
                    }
                    c.send_text(&text)?;
                    if !mem.question.is_empty() {
                        mem.question.clear(); // answered (it stays in the task's outcome)
                        mem.save();
                    }
                }
                Ok(Cmd::ClearMemory) => {
                    mem.clear();
                    mem.save();
                    c.set_memory("")?; // the brain forgets its follow-ups too
                    c.set_memory(&mem.context())?;
                    say(ui, "memory cleared".into());
                }
                Ok(Cmd::LiveStart) => {
                    awake_until = Instant::now() + AWAKE;
                    c.live_start(s.live_provider.as_deref(), s.speak)?;
                }
                Ok(Cmd::LiveStop) => {
                    c.live_stop()?;
                    if let Some(p) = &player {
                        p.flush();
                    }
                }
                Ok(Cmd::Audio(pcm)) => c.send_audio(&pcm)?,
                Ok(Cmd::Stop) => {
                    c.user_stop()?; // denies an open confirmation too
                    if let Some(p) = &player {
                        p.flush();
                    }
                    crate::show_confirm("");
                    say(ui, "stopped by you".into());
                    // The session ends: nothing typed later can land in a stopped one.
                    return Ok(());
                }
                Ok(Cmd::Quit) | Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if let Some(event) = c.pump(Duration::from_millis(20))? {
            match event {
                BrainEvent::LiveActivity(a) if a.who == Speaker::Agent && a.interrupted == Some(true) => {
                    // Barge-in: the user spoke over the reply, which stops at once.
                    if let Some(p) = &player {
                        p.flush();
                        say(ui, "voice: cut, you spoke over it".into());
                    }
                }
                BrainEvent::LiveState(l) => {
                    ui(Update::Live(l.on));
                    live_on = l.on;
                    carry.live = l.on;
                    let mut line = format!(
                        "live {} {}",
                        if l.on { "on" } else { "off" },
                        l.provider.unwrap_or_default()
                    );
                    if let Some(e) = l.error {
                        line.push_str(&format!(": {e}"));
                    }
                    say(ui, line);
                }
                BrainEvent::LiveTranscript(t) => {
                    let done = t.is_final != Some(false);
                    if t.role == Speaker::User {
                        heard = t.text;
                        if done {
                            crate::live_notice(&format!("Heard: {heard}"));
                            say(ui, format!("heard: {}", std::mem::take(&mut heard)));
                        }
                    } else {
                        if !heard.is_empty() {
                            crate::live_notice(&format!("Heard: {heard}"));
                            say(ui, format!("heard: {}", std::mem::take(&mut heard)));
                        }
                        if done {
                            crate::live_notice(&format!("Freefall: {}", t.text));
                            say(ui, format!("agent: {}", t.text));
                        }
                    }
                }
                BrainEvent::ConfirmRequest(r) if !c.stopped() && s.auto_answer.is_some() => {
                    // "no" answers the model's own questions (an `ask` line, worded
                    // as a question); the gate's checks of a line are approved, as a
                    // user searching would approve "press enter".
                    let approved = s.auto_answer == Some(true) || !r.summary.trim_end().ends_with('?');
                    say(ui, format!("confirm? {} (auto-answered {approved})", r.summary));
                    c.answer_confirm(approved)?;
                }
                BrainEvent::ConfirmRequest(r) if !c.stopped() => {
                    while confirms.try_recv().is_ok() {} // answers to nothing
                    say(ui, format!("confirm? {}", r.summary));
                    crate::show_confirm(&r.summary);
                    // It asks on a card over the app at work, with Live on
                    // too, so the user never leaves it (owner's call,
                    // TICKETS.md #7). Freefall coming forward and going back
                    // made approved taps stale (#22).
                    crate::show_card(&r.summary);
                    asking = Some(Instant::now() + Duration::from_secs_f64(r.countdown_s.clamp(1.0, 120.0)));
                }
                BrainEvent::Commands(batch) => {
                    for cmd in &batch.cmds {
                        say(ui, format!("cmd {} {}", cmd.cmd_id, cmd.line));
                    }
                }
                BrainEvent::TaskUpdated(t) => {
                    say(ui, format!("task {} {}: {}", t.task_id, t.state, t.title));
                    // Busy while any task is active (a queued one doesn't end it).
                    let id = t.task_id.to_string();
                    // What a lost connection would cut off.
                    if t.state == "active" {
                        active = Some(id.clone());
                        // Asked by voice while the cut-off one waited: it replaces it.
                        cut_off = false;
                        carry.lost = None;
                        carry.task = Some(t.title.clone());
                    } else if active.as_ref() == Some(&id) {
                        active = None;
                        carry.task = None;
                    }
                    if t.state == "active" {
                        said_from.entry(id.clone()).or_insert(c.said.len());
                        running.insert(id);
                    } else if t.state != "queued" {
                        running.remove(&id);
                        let from = said_from.remove(&id).unwrap_or(c.said.len()).min(c.said.len());
                        let last = c.said[from..].last().cloned().unwrap_or_default();
                        let outcome = match (t.state.as_str(), last.is_empty()) {
                            ("done", false) => last,
                            ("done", true) => "done".to_string(),
                            (state, true) => format!("not finished ({state})"),
                            (state, false) => format!("not finished ({state}); {last}"),
                        };
                        mem.record(&t.title, &outcome);
                        // The brain says when a task ended asking the user something.
                        if let Some(q) = t.question.as_deref().filter(|q| !q.trim().is_empty()) {
                            mem.ask(q);
                            // Typed: Freefall comes forward with the question, as it
                            // does to confirm. Live asks and hears the answer by voice.
                            if !live_on {
                                ui(Update::Asked(q.to_string()));
                                if let Err(e) = ferrotwin_apps::launch(APP_ID) {
                                    say(ui, format!("could not come forward to ask: {e:?}"));
                                }
                            }
                        }
                        mem.save();
                        c.set_memory(&mem.context())?;
                    } else {
                        running.remove(&id);
                    }
                    // Also after it ends: the last frames show how it went.
                    awake_until = Instant::now() + AWAKE;
                    ui(Update::Busy(!running.is_empty()));
                    // Freefall never sees its own screen, and with one app only
                    // that app: a task started here (or by voice) brings it.
                    if t.state == "active" {
                        bring_forward(ui, &shared);
                    }
                }
                BrainEvent::Error(e) => {
                    say(ui, format!("brain error {}: {}", e.code, e.message));
                    // Not the user's own Stop: Freefall comes forward and says why.
                    let ends_task = matches!(
                        e.code.as_str(),
                        "max_turns" | "timeout" | "stuck" | "stopped" | "error" | "unverified" | "instant"
                    );
                    if ends_task && !c.stopped() && !e.message.is_empty() {
                        ui(Update::Stopped(e.message.clone()));
                        if let Err(err) = ferrotwin_apps::launch(APP_ID) {
                            say(ui, format!("could not come forward: {err:?}"));
                        }
                    }
                }
                BrainEvent::Label(l) => ui(Update::Status(l.label)),
                _ => {}
            }
        }
        for r in &c.results[shown_results..] {
            let observed = r.observed.as_ref().map(|o| o.to_string()).unwrap_or_default();
            say(
                ui,
                format!(
                    "result {} ok={} {}{}",
                    r.cmd_id,
                    r.ok,
                    r.error.as_deref().unwrap_or_default(),
                    observed
                ),
            );
            // One app only: say plainly why another app was refused.
            if !r.ok && r.error.as_deref().is_some_and(|e| e.starts_with("off_target_app")) {
                if let Reach::App(_) = &s.reach {
                    ui(Update::Status(format!(
                        "Freefall may only use {} now. To let it open other apps, set \"Freefall may use\" to Whole phone.",
                        s.label
                    )));
                }
            }
        }
        shown_results = c.results.len();
        for line in &c.said[shown_said..] {
            say(ui, format!("say: {line}"));
        }
        shown_said = c.said.len();
        while let Some(bytes) = c.voice.pop_front() {
            player.get_or_insert_with(Player::start).play(voice::samples(&bytes));
        }
        if let Some(p) = player
            .as_ref()
            .filter(|_| voice_tick.elapsed() >= Duration::from_secs(1))
        {
            // Nothing more played in the last second: the reply has ended.
            voice_tick = Instant::now();
            let now = p.played();
            if now == played_at && now > reply_from {
                say(
                    ui,
                    format!("voice: played {:.1} s", (now - reply_from) as f64 / voice::RATE as f64),
                );
                reply_from = now;
            }
            played_at = now;
        }
        let watch = live_on || !running.is_empty() || asking.is_some() || Instant::now() < awake_until;
        if watch != watching {
            watching = watch;
            say(
                ui,
                if watch {
                    "screen: sending again".into()
                } else {
                    format!("screen: not sent while there is nothing to do ({sent_frames} frames so far)")
                },
            );
        }
        if watch && !c.stopped() && last_frame.elapsed() >= Duration::from_secs(1) {
            last_frame = Instant::now();
            match c.capture_once() {
                Ok(true) => {
                    sent_frames += 1;
                    no_frame_logged = false;
                    if sent_frames == 1 || sent_frames % 30 == 0 {
                        say(ui, format!("frames sent: {sent_frames}"));
                    }
                }
                Ok(false) => {
                    if !no_frame_logged {
                        let why = c.log.last().cloned().unwrap_or_default();
                        say(
                            ui,
                            format!(
                                "no frame ({why}): is {} in front? [{}]",
                                s.label,
                                backends::front_windows()
                            ),
                        );
                        no_frame_logged = true;
                    }
                }
                Err(e) => say(ui, format!("capture: {e}")),
            }
        }
    }
}

fn say(ui: &impl Fn(Update), line: String) {
    log::info!("freefall: {line}");
    log_to_file(&line);
    ui(Update::Log(line));
}

/// `files/freefall.log`: the lines since the user last tapped Connect, kept
/// after logcat rotates (a phone's buffer holds minutes). Reconnects append
/// to it; each Connect moves the older logs up to `freefall.log.1` (the one
/// before) .. `freefall.log.5`, so a dropped connection never loses what led
/// up to it. Read with `adb shell run-as dev.freefall.android cat files/freefall.log`.
static LOG_FILE: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);
const OLD_LOGS: usize = 5;

fn start_log_file() {
    let dir = ferrotwin::platform::data_dir();
    rotate_logs(&dir);
    *LOG_FILE.lock().unwrap() = std::fs::File::create(dir.join("freefall.log")).ok();
}

/// freefall.log becomes freefall.log.1, .1 becomes .2, .. and the oldest goes.
fn rotate_logs(dir: &std::path::Path) {
    let name = |i: usize| match i {
        0 => dir.join("freefall.log"),
        i => dir.join(format!("freefall.log.{i}")),
    };
    for i in (0..OLD_LOGS).rev() {
        let _ = std::fs::rename(name(i), name(i + 1));
    }
}

fn log_to_file(line: &str) {
    use std::io::Write;
    if let Some(f) = LOG_FILE.lock().unwrap().as_mut() {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let _ = writeln!(f, "{}.{:03} {line}", t.as_secs(), t.subsec_millis());
    }
}

/// Put an app Freefall may work in in front, unless one is: the bound app,
/// or with the whole phone the last app used (none yet: the home screen).
fn bring_forward(ui: &impl Fn(Update), shared: &Shared) {
    let ready = match &shared.reach {
        Reach::App(p) => backends::in_front(p),
        Reach::Phone => !backends::in_front(APP_ID),
    };
    if ready {
        return;
    }
    // The last app used may be the home screen, which doesn't launch by
    // package: Home it is then.
    match work_app(shared).map(|p| (ferrotwin_apps::launch(&p), p)) {
        Some((Ok(()), _)) => {}
        Some((Err(e), package)) if !package.contains("launcher") => {
            say(ui, format!("could not open {package}: {e:?}"));
        }
        _ => {
            ferrotwin_accessibility::global_action(ferrotwin_accessibility::A11yGlobalAction::Home);
        }
    }
}

/// Streams a recorded request into Live as if spoken, in real time, then
/// `tail` of silence so the model hears the end of the turn.
pub fn play_recording(cmds: Sender<Cmd>, pcm24: Vec<i16>, tail: Duration) {
    thread::spawn(move || {
        const CHUNK: usize = 960; // 40 ms at 24 kHz
        let silence = vec![0i16; CHUNK];
        let chunks = pcm24
            .chunks(CHUNK)
            .map(<[i16]>::to_vec)
            .chain(std::iter::repeat_n(silence, (tail.as_millis() / 40) as usize));
        let start = Instant::now();
        for (i, chunk) in chunks.enumerate() {
            if cmds.send(Cmd::Audio(chunk)).is_err() {
                return;
            }
            let due = start + Duration::from_millis(40 * (i as u64 + 1));
            thread::sleep(due.saturating_duration_since(Instant::now()));
        }
        log::info!("freefall: recorded request played");
    });
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_connect_keeps_the_older_logs() {
        let dir = std::env::temp_dir().join(format!("freefall-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
        for i in 0..=OLD_LOGS + 1 {
            rotate_logs(&dir);
            std::fs::write(dir.join("freefall.log"), format!("connect {i}")).unwrap();
        }
        let last = OLD_LOGS + 1;
        assert_eq!(read("freefall.log").as_deref(), Some(format!("connect {last}").as_str()));
        assert_eq!(read("freefall.log.1").as_deref(), Some(format!("connect {}", last - 1).as_str()));
        assert_eq!(
            read(&format!("freefall.log.{OLD_LOGS}")).as_deref(),
            Some(format!("connect {}", last - OLD_LOGS).as_str())
        );
        assert_eq!(read(&format!("freefall.log.{}", OLD_LOGS + 1)), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cut_off_task_goes_on_soon_after_once_the_phone_is_unlocked() {
        let soon = Duration::from_secs(155);
        let late = RESUME_WITHIN + Duration::from_secs(1);
        assert_eq!(cut_off_task(soon, true), CutOff::GoOn);
        assert_eq!(cut_off_task(soon, false), CutOff::WaitForUnlock);
        assert_eq!(cut_off_task(late, true), CutOff::GiveUp);
        assert_eq!(cut_off_task(late, false), CutOff::GiveUp);
    }

    #[test]
    fn a_loss_counts_from_the_first_one() {
        let first = SystemTime::now() - Duration::from_secs(100);
        let mut c = Carry { lost: Some(first), ..Carry::default() };
        c.lost.get_or_insert_with(SystemTime::now);
        assert!(c.gone() >= Duration::from_secs(100));
        assert_eq!(Carry::default().gone(), Duration::ZERO);
    }

    #[test]
    fn a_task_cut_off_twice_is_noted_once() {
        let once = resumed("check the thread for formal verification");
        assert!(once.starts_with("check the thread for formal verification ("));
        assert_eq!(resumed(&once), once);
    }
}
