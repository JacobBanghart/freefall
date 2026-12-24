//! Freefall for Android: a thin client of the Freefall brain, like the
//! Windows and Linux clients, on the same Rust core (clients/core).
//!
//! The user picks one app (its package) and a mode, then types a request or
//! starts Live mode and talks. The session (agent.rs) runs on a worker
//! thread: it sends that app's screenshot and element table each second,
//! and runs the brain's command lines through the core's mode gate on the
//! Android backends (backends.rs). Dry-run, the default, posts nothing.
//!
//! Stop is Esc twice on a phone: the app's Stop button, the accessibility
//! button (the system's floating button, always on top) and the Stop on the
//! microphone's notification all stop the session for good.
//!
//! The brain listens on loopback only. On the emulator, `adb reverse
//! tcp:8765 tcp:8765` makes the phone's 127.0.0.1:8765 the computer's.

use std::sync::Mutex;
use std::sync::mpsc::Sender;
use std::time::Duration;

use ferrotwin_microphone::{ForegroundEvent, ForegroundNotice, MicEvent, MicOptions, MicPermission, MicStop};
use freefall_client_core::protocol::{DEFAULT_BRAIN_URL, Mode};
use serde_json::Value;

pub mod agent;
pub mod audio;
pub mod backends;
pub mod claude;
pub mod gemini;
pub mod memory;
pub mod update;
pub mod voice;

use agent::{Cmd, Settings, Update};

/// The edge glow while Freefall is at work (ARGB): the icon's light green.
const GLOW: u32 = 0xF0_5E_E0_B5;
use backends::Reach;

uniffi::setup_scaffolding!();

/// The session's channels while one runs.
static SESSION: Mutex<Option<agent::Handle>> = Mutex::new(None);
/// The open microphone's recording, while Live listens.
static MIC: Mutex<Option<MicStop>> = Mutex::new(None);
/// The log's last lines, newest last.
const LOG_LINES: usize = 60;

const MODES: [Mode; 3] = [Mode::DryRun, Mode::Background, Mode::Drive];

/// ferrotwin.toml's `start`: runs once at launch, before any screen.
#[uniffi::export]
pub fn start() {
    ferrotwin::i18n::install(ferrotwin::catalog!());
    ferrotwin_accessibility::on_connected(|up| {
        HomeModel::shared().update(|h| h.refresh_status(up));
    });
    // The accessibility button (on top of every app) stops a session; with
    // none running it opens Freefall.
    // An answer on the confirmation card over the work app.
    ferrotwin_accessibility::on_card(|approved| {
        log::info!("freefall: card answered {approved}");
        if let Some(s) = SESSION.lock().unwrap().as_ref() {
            let _ = s.confirms.send(approved);
        }
        HomeModel::shared().update(|h| h.has_confirm = false);
    });
    ferrotwin_accessibility::on_button(|| {
        if backends::agent_just_touched() {
            // The model's own tap landed on the button: not the user's Stop.
            log::info!("freefall: accessibility button pressed by the agent's tap: ignored");
        } else if SESSION.lock().unwrap().is_some() {
            log::info!("freefall: accessibility button: stop");
            stop_session();
        } else if let Err(e) = ferrotwin_apps::launch(agent::APP_ID) {
            log::warn!("freefall: could not open Freefall: {e:?}");
        }
    });
    ferrotwin_microphone::on_foreground(|e| match e {
        ForegroundEvent::Stopped { by_user: true } => {
            log::info!("freefall: notification Stop");
            stop_session();
        }
        ForegroundEvent::Refused { message } => {
            // Live would hear nothing: say so, and turn it off.
            log::warn!("freefall: Android refused the microphone service: {message}");
            stop_mic();
            send(Cmd::LiveStop);
            HomeModel::shared()
                .update(|h| h.status = "Android wouldn't let Freefall listen. Open Freefall and tap Start Live".into());
        }
        _ => {}
    });
}

/// `freefall.json` in the app's files directory (put there with `adb shell
/// run-as` on a debug build), for repeatable emulator runs:
/// `{"brain": "...", "package": "...", "mode": "dry-run", "request": "...",
/// "autostart": true, "live": false, "recording": "request.wav", "provider": "...",
/// "speak": true, "token": "...", "anthropic_key": "...", "gemini_key": "..."}`.
/// `"brain": "phone"` runs the brain on the phone with `anthropic_key`, and
/// Live with `gemini_key`. The token and the keys stay in the app's private
/// files.
fn read_config() -> Option<Value> {
    let path = ferrotwin::platform::data_dir().join("freefall.json");
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text)
        .map_err(|e| log::warn!("freefall: freefall.json: {e}"))
        .ok()
}

/// The choices made on screen go back into freefall.json at connect (the
/// rest of it, the token included, is kept), so an update or a restart
/// doesn't put "Freefall may use" back to one app.
fn save_choices(brain: &str, package: &str, reach: u32, mode: Mode) {
    let mut cfg = read_config().filter(Value::is_object).unwrap_or_else(|| serde_json::json!({}));
    cfg["brain"] = brain.into();
    cfg["package"] = package.into();
    cfg["reach"] = if reach == 1 { "phone" } else { "app" }.into();
    cfg["mode"] = mode.as_str().into();
    let dir = ferrotwin::platform::data_dir();
    let tmp = dir.join(".freefall.json.tmp");
    if std::fs::write(&tmp, cfg.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join("freefall.json"));
    }
}

/// The card over the work app (ferrotwin's accessibility overlay) for a
/// confirmation: an action reads as a request, the model's `ask` is already
/// a question. Cleared with the in-app one by `show_confirm("")`.
pub(crate) fn show_card(summary: &str) {
    let text = if summary.trim_end().ends_with('?') {
        summary.to_string()
    } else {
        format!("Freefall wants to {summary}. OK?")
    };
    ferrotwin_accessibility::card(Some(ferrotwin_accessibility::A11yCard {
        text,
        yes: "Approve".into(),
        no: "Deny".into(),
    }));
}

/// Shows (or with "" clears) a confirmation the session waits on. Clearing
/// it takes the card away too.
pub(crate) fn show_confirm(summary: &str) {
    if summary.is_empty() {
        ferrotwin_accessibility::card(None);
    }
    let summary = summary.to_string();
    HomeModel::shared().update(move |h| {
        h.has_confirm = !summary.is_empty();
        h.confirm = summary;
    });
}

fn send(cmd: Cmd) -> bool {
    SESSION
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|s| s.cmds.send(cmd).is_ok())
}

/// Stop from anywhere: the session stops for good and the microphone ends.
fn stop_session() {
    stop_mic();
    ferrotwin_accessibility::card(None);
    if let Some(s) = SESSION.lock().unwrap().as_ref() {
        let _ = s.confirms.send(false);
        let _ = s.cmds.send(Cmd::Stop);
    }
}

fn live_notice_text(text: &str) -> ForegroundNotice {
    let mut text: String = text.chars().take(240).collect();
    if text.is_empty() {
        text = "Live mode hears you and sees the app you chose".into();
    }
    ForegroundNotice {
        title: "Freefall is listening".into(),
        text,
        stop_label: "Stop".into(),
        channel_name: "Live mode".into(),
    }
}

/// What Live heard or said, in the listening notification: the bound app is
/// in front, so it's the one place to see it.
pub(crate) fn live_notice(text: &str) {
    if MIC.lock().unwrap().is_some() {
        ferrotwin_microphone::start_foreground(live_notice_text(text));
    }
}

fn stop_mic() {
    if let Some(stop) = MIC.lock().unwrap().take() {
        stop.stop();
    }
    ferrotwin_microphone::stop_foreground();
}

/// A WAV file into Live as if spoken, after Live has had a moment to connect.
fn play_wav(path: std::path::PathBuf, cmds: Sender<Cmd>) {
    std::thread::spawn(move || {
        match std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|b| audio::read_wav(&b))
        {
            Ok((pcm, rate)) => {
                let pcm24 = audio::Upsampler::default().convert(&pcm, rate);
                log::info!(
                    "freefall: playing {} ({:.1} s at {rate} Hz) into Live",
                    path.display(),
                    pcm.len() as f64 / rate as f64
                );
                std::thread::sleep(Duration::from_secs(3));
                agent::play_recording(cmds, pcm24, Duration::from_secs(8));
            }
            Err(e) => log::warn!("freefall: recording {}: {e}", path.display()),
        }
    });
}

/// The microphone into Live: 16 kHz from the recorder, 24 kHz on the wire.
fn start_mic(cmds: Sender<Cmd>) {
    let mut options = MicOptions::open_mic();
    options.sample_rate = ferrotwin_microphone::SPEECH_RATE;
    options.frame_ms = 40;
    let mut stream = ferrotwin_microphone::record(options);
    *MIC.lock().unwrap() = Some(stream.stopper());
    std::thread::spawn(move || {
        let mut up = audio::Upsampler::default();
        // The loudest sample each 5 s, for the first half minute: a phone that
        // reads zeros shows here (the session log keeps it).
        let (mut peak, mut samples, mut reports) = (0i32, 0usize, 0);
        while let Some(event) = stream.recv() {
            match event {
                MicEvent::Frame(pcm) => {
                    if reports < 6 {
                        peak = pcm.iter().fold(peak, |m, s| m.max((*s as i32).abs()));
                        samples += pcm.len();
                        if samples >= 5 * ferrotwin_microphone::SPEECH_RATE as usize {
                            log::info!("freefall: microphone level: peak {peak} of 32767");
                            (peak, samples, reports) = (0, 0, reports + 1);
                        }
                    }
                    if cmds.send(Cmd::Audio(up.push(&pcm))).is_err() {
                        break;
                    }
                }
                MicEvent::Started { route } => log::info!("freefall: microphone on ({route:?})"),
                MicEvent::Silenced(true) => {
                    log::warn!("freefall: Android silenced the microphone");
                    live_notice("Android muted the microphone: open Freefall and start Live again");
                    HomeModel::shared().update(|h| h.status = "Android muted the microphone".into());
                }
                MicEvent::Ended(e) => log::info!("freefall: microphone ended {e:?}"),
                _ => {}
            }
        }
    });
}

ferrotwin::screen! {
    /// The one screen: which app, which mode, the request, Live, Stop, and
    /// what happened.
    pub struct Home {
        status: String,
        accessibility_on: bool,
        mic_ok: bool,
        notices_ok: bool,
        brain: String,
        /// What Freefall may use: 0 one app (app_package), 1 the whole phone.
        reach: u32,
        /// The bound app's package, e.g. com.android.settings.
        app_package: String,
        mode: u32,
        request: String,
        running: bool,
        live: bool,
        /// A task is running (the brain's task.updated says active).
        busy: bool,
        /// The edge glow is on: while Live listens or a task runs.
        glowing: bool,
        has_confirm: bool,
        confirm: String,
        /// The agent's last question, until it's answered.
        has_question: bool,
        question: String,
        /// Why the last task stopped without finishing, until the next request.
        has_stopped: bool,
        stopped: String,
        log: String,
        /// From freefall.json: a recording played into Live instead of the microphone.
        recording: String,
        /// From freefall.json: a request the phone's text to speech says into Live.
        spoken_request: String,
        /// From freefall.json, emulator suites only: "yes" or "no" answers every
        /// Approve/Deny at once.
        auto_answer: String,
        provider: String,
        /// From freefall.json `"speak": false`: Live answers in text only.
        silent: bool,
        /// From freefall.json `"token"`: the brain's session token, for a brain at a
        /// Tailscale address. Not shown on screen (no field types it in yet).
        token: String,
        /// From freefall.json `"anthropic_key"`: the key the brain on the phone
        /// (`"brain": "phone"`) calls its model with. Never shown or logged.
        anthropic_key: String,
        /// From freefall.json `"gemini_key"`: Live's key (Gemini Live) with the
        /// brain on the phone. Never shown or logged.
        gemini_key: String,
        autostart_request: String,
        autostart_live: bool,
        configured: bool,
    }

    impl Home {
        fn load(&mut self) {
            self.configure();
            self.refresh_status(ferrotwin_accessibility::enabled());
            self.refresh_permissions();
        }

        fn turn_on_accessibility(&mut self) {
            ferrotwin_accessibility::open_settings();
        }

        fn allow_mic(&mut self) {
            ferrotwin_microphone::request_permission(|p| {
                log::info!("freefall: microphone permission {p:?}");
                HomeModel::shared().update(|h| h.refresh_permissions());
            });
        }

        fn allow_notices(&mut self) {
            ferrotwin_microphone::request_notices(|allowed| {
                log::info!("freefall: notifications allowed {allowed}");
                HomeModel::shared().update(|h| h.refresh_permissions());
            });
        }

        /// Connecting stays on Freefall: the app it works in comes forward
        /// when a task starts (task.updated active), not before.
        fn connect(&mut self) {
            self.open_session(false, None);
        }

        /// `open_app`: the bound app comes forward at once.
        /// `after_update`: an update cut a session off, with Live on or off.
        fn open_session(&mut self, open_app: bool, after_update: Option<bool>) {
            if self.running {
                return;
            }
            if !ferrotwin_accessibility::enabled() {
                self.status = "Turn on Freefall in Settings › Accessibility first".into();
                return;
            }
            let (reach, label) = if self.reach == 1 {
                // Every app the launcher lists; one first seen in front (the home
                // screen) joins them. Never the system's windows.
                let apps = ferrotwin_apps::launcher_apps().into_iter().map(|a| a.package_name).collect();
                ferrotwin_accessibility::set_readable(apps);
                (Reach::Phone, "the whole phone".to_string())
            } else {
                let package = self.app_package.trim().to_string();
                let label = ferrotwin_apps::label(&package).unwrap_or_else(|| package.clone());
                // Android reads and captures only this app (and Freefall's own windows).
                ferrotwin_accessibility::set_readable(backends::app_packages(&package));
                (Reach::App(package), label)
            };
            save_choices(self.brain.trim(), self.app_package.trim(), self.reach, MODES[self.mode.min(2) as usize]);
            let settings = Settings {
                brain: self.brain.trim().to_string(),
                reach,
                label,
                mode: MODES[self.mode.min(2) as usize],
                live_provider: (!self.provider.is_empty()).then(|| self.provider.clone()),
                speak: !self.silent,
                token: (!self.token.is_empty()).then(|| self.token.clone()),
                anthropic_key: (!self.anthropic_key.is_empty()).then(|| self.anthropic_key.clone()),
                gemini_key: (!self.gemini_key.is_empty()).then(|| self.gemini_key.clone()),
                open_app,
                after_update,
                auto_answer: match self.auto_answer.as_str() {
                    "yes" => Some(true),
                    "no" => Some(false),
                    _ => None,
                },
            };
            let handle = agent::spawn(settings, |u| HomeModel::shared().update(move |h| h.apply(u)));
            *SESSION.lock().unwrap() = Some(handle);
            self.running = true;
            self.log.clear();
        }

        fn send_request(&mut self) {
            let text = self.request.trim().to_string();
            if text.is_empty() {
                return;
            }
            // Not connected yet: Send connects first, as Live does.
            if !self.running {
                self.open_session(false, None);
                if !self.running {
                    return;
                }
            }
            if send(Cmd::Text(text)) {
                self.request.clear();
                self.has_question = false;
                self.has_stopped = false;
            } else {
                self.status = "Couldn't reach the session; tap Connect".into();
            }
        }

        fn toggle_live(&mut self) {
            if !self.running {
                // One tap: connect, then Live.
                self.open_session(false, None);
                if !self.running {
                    return;
                }
            }
            if self.live {
                stop_mic();
                send(Cmd::LiveStop);
                return;
            }
            let cmds = SESSION.lock().unwrap().as_ref().map(|s| s.cmds.clone());
            let Some(cmds) = cmds else { return };
            if !self.recording.is_empty() || !self.spoken_request.is_empty() {
                // Emulator tests: a request played in instead of the microphone.
                let _ = cmds.send(Cmd::LiveStart);
                if !self.recording.is_empty() {
                    let path = ferrotwin::platform::data_dir().join(&self.recording);
                    play_wav(path, cmds);
                    self.status = format!("Live: playing {}", self.recording);
                } else {
                    // The phone's own text to speech says the request into a
                    // file, which then plays into Live as if spoken.
                    let path = ferrotwin::platform::data_dir().join("spoken-request.wav");
                    let file = path.display().to_string();
                    ferrotwin_speech::synthesize_to_file(&self.spoken_request, &file, Some("en-US"), move |end| {
                        log::info!("freefall: spoken request synthesized: {end:?}");
                        play_wav(path, cmds);
                    });
                    self.status = "Live: saying the request".into();
                }
                return;
            }
            if ferrotwin_microphone::permission() != MicPermission::Granted {
                ferrotwin_microphone::request_permission(|p| {
                    log::info!("freefall: microphone permission {p:?}");
                });
                self.status = "Allow the microphone, then start Live again".into();
                return;
            }
            // The order matters: Android lets the microphone service start only
            // while Freefall is on screen, so it starts first; then Live. The
            // user stays here: a task brings the app it works in forward
            // (task.updated active). Going to the last app used at once threw
            // the user into whatever that was, such as Settings.
            ferrotwin_microphone::start_foreground(live_notice_text("Listening. Say what you need."));
            let _ = cmds.send(Cmd::LiveStart);
            start_mic(cmds.clone());
            self.status = "Live: listening".into();
        }

        fn stop(&mut self) {
            stop_session();
        }

        /// Forget recent tasks and the open question, here and in the brain.
        fn clear_memory(&mut self) {
            if !send(Cmd::ClearMemory) {
                let mut mem = memory::Memory::load(&memory::Memory::file());
                mem.clear();
                mem.save();
            }
            self.has_question = false;
            self.status = "Memory cleared".into();
        }

        fn disconnect(&mut self) {
            stop_mic();
            ferrotwin_accessibility::card(None);
            if let Some(s) = SESSION.lock().unwrap().take() {
                let _ = s.confirms.send(false);
                let _ = s.cmds.send(Cmd::Quit);
            }
            self.running = false;
            self.live = false;
        }

        fn approve(&mut self) {
            self.answer(true);
        }

        fn deny(&mut self) {
            self.answer(false);
        }
    }

    view(on_enter: load) {
        Scroll {
            Column(gap: sm, padding: lg) {
                Text("Freefall", style: title, id: "title")
                Text(status, style: caption, id: "status")
                Card(gap: sm, padding: md) {
                    Text("Permissions", id: "permissions")
                    if accessibility_on {
                        Text("Accessibility: on. Freefall sees and acts only where you allow below.", style: caption, id: "accessibility-ok")
                    } else {
                        Button("Turn on accessibility", action: turn_on_accessibility, id: "accessibility")
                        Text("Then pick Freefall and turn it on. If it's greyed out: App info › ⋮ › Allow restricted settings.", style: caption, id: "accessibility-hint")
                    }
                    if mic_ok {
                        Text("Microphone: allowed, for Live.", style: caption, id: "mic-ok")
                    } else {
                        Button("Allow the microphone", action: allow_mic, id: "mic")
                    }
                    if notices_ok {
                        Text("Notifications: allowed. Live shows what it hears there.", style: caption, id: "notices-ok")
                    } else {
                        Button("Allow notifications", action: allow_notices, id: "notices")
                    }
                    Text("There's no screen-recording permission: Freefall sees the app in front through accessibility.", style: caption, id: "no-recording")
                }
                TextField(brain, placeholder: "Brain (ws://127.0.0.1:8765/v1/session)", id: "brain")
                Segmented(bind: reach, options: ["One app", "Whole phone"], label: "Freefall may use", enabled: !running, id: "reach")
                if reach == 0 {
                    TextField(app_package, placeholder: "App package, e.g. com.android.settings", id: "package")
                } else {
                    Text("Freefall sees and acts in whatever app is in front, and opens apps itself. Never its own screen, the notification shade or the keyboard. What it sees goes to the brain's models.", style: caption, id: "reach-phone")
                }
                Segmented(bind: mode, options: ["Dry run", "Background", "Drive"], label: "Mode", id: "mode")
                Row(gap: sm) {
                    Button("Connect", action: connect, id: "connect")
                    Button("Disconnect", action: disconnect, style: plain, id: "disconnect")
                    Button("Stop", action: stop, style: destructive, id: "stop")
                }
                if has_stopped {
                    Card(gap: xs, padding: md) {
                        Text("Freefall stopped", style: caption, id: "stopped-label")
                        Text(stopped, id: "stopped")
                    }
                }
                if has_question {
                    Card(gap: xs, padding: md) {
                        Text("Freefall asks", style: caption, id: "question-label")
                        Text(question, id: "question")
                        Text("Answer below and tap Send.", style: caption, id: "question-hint")
                    }
                }
                TextField(request, placeholder: "Ask Freefall", style: field, lines: 4, height: 110, padding: md, border: border, radius: card, id: "request")
                Row(gap: sm) {
                    Button("Send", action: send_request, id: "send")
                    Button("Clear memory", action: clear_memory, style: plain, id: "clear-memory")
                }
                if live {
                    Button("Stop Live", action: toggle_live, style: plain, id: "live")
                } else {
                    Button("Start Live", action: toggle_live, id: "live")
                }
                if has_confirm {
                    Card(gap: sm, padding: md) {
                        Text(confirm, id: "confirm")
                        Row(gap: sm) {
                            Button("Approve", action: approve, id: "approve")
                            Button("Deny", action: deny, style: plain, id: "deny")
                        }
                    }
                }
                Text(log, style: caption, id: "log")
            }
        }
    }
}

impl Home {
    /// freefall.json, once: when the screen first shows, or before it when an
    /// update is picked up with no screen.
    fn configure(&mut self) {
        if !self.configured {
            self.configured = true;
            if let Some(cfg) = read_config() {
                self.apply_config(&cfg);
            }
            // A question left open before a restart or an update comes back.
            let mem = memory::Memory::load(&memory::Memory::file());
            if !mem.question.is_empty() {
                self.question = mem.question;
                self.has_question = true;
            }
        }
        if self.brain.is_empty() {
            self.brain = DEFAULT_BRAIN_URL.into();
        }
        if self.app_package.is_empty() {
            self.app_package = "com.android.settings".into();
        }
    }

    fn refresh_permissions(&mut self) {
        self.mic_ok = ferrotwin_microphone::permission() == MicPermission::Granted;
        self.notices_ok = ferrotwin_microphone::notices_allowed();
    }

    fn refresh_status(&mut self, up: bool) {
        self.accessibility_on = up;
        if !self.running {
            self.status = if up {
                "Ready".into()
            } else {
                "Accessibility is off".into()
            };
        }
        // An update ended the app in the middle of a session: it goes on, with
        // no screen needed.
        if up && !self.running {
            if let Some(live) = update::cut_off() {
                self.configure();
                self.autostart_request.clear();
                self.autostart_live = false;
                log::info!("freefall: updated in a session (live {live}): connecting again");
                self.open_session(false, Some(live));
                if live && self.running {
                    self.live = true;
                    let cmds = SESSION.lock().unwrap().as_ref().map(|s| s.cmds.clone());
                    if let Some(cmds) = cmds {
                        ferrotwin_microphone::start_foreground(live_notice_text("Listening. Say what you need."));
                        start_mic(cmds);
                    }
                }
            }
        }
        // An autostart from freefall.json waits for the service.
        if up && !self.running && (!self.autostart_request.is_empty() || self.autostart_live) {
            let request = std::mem::take(&mut self.autostart_request);
            let live = std::mem::take(&mut self.autostart_live);
            self.open_session(!live, None);
            if !request.is_empty() {
                // After session.created and the app's launch, or later: the
                // suite sends one after an idle spell ("request_after_s").
                let after = read_config().and_then(|c| c.get("request_after_s")?.as_u64()).unwrap_or(4);
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(after));
                    send(Cmd::Text(request));
                });
            }
            if live {
                // Now, while Freefall is on screen: Android lets the
                // microphone start only then.
                self.toggle_live();
            }
        }
    }

    fn apply_config(&mut self, cfg: &Value) {
        let s = |k: &str| cfg.get(k).and_then(Value::as_str).map(str::to_string);
        if let Some(v) = s("brain") {
            self.brain = v;
        }
        if let Some(v) = s("package") {
            self.app_package = v;
        }
        if let Some(v) = s("reach") {
            self.reach = u32::from(v == "phone");
        }
        if let Some(m) = s("mode").and_then(|m| Mode::parse(&m)) {
            self.mode = MODES.iter().position(|x| *x == m).unwrap_or(0) as u32;
        }
        self.recording = s("recording").unwrap_or_default();
        self.spoken_request = s("spoken_request").unwrap_or_default();
        self.auto_answer = s("auto_answer").unwrap_or_default();
        self.provider = s("provider").unwrap_or_default();
        self.silent = cfg.get("speak").and_then(Value::as_bool) == Some(false);
        self.token = s("token").unwrap_or_default();
        self.anthropic_key = s("anthropic_key").unwrap_or_default();
        self.gemini_key = s("gemini_key").unwrap_or_default();
        if cfg.get("autostart").and_then(Value::as_bool) == Some(true) {
            self.autostart_request = s("request").unwrap_or_default();
            self.autostart_live = cfg.get("live").and_then(Value::as_bool) == Some(true);
        }
        log::info!(
            "freefall: config: {} in {:?}",
            self.app_package,
            MODES[self.mode.min(2) as usize]
        );
    }

    fn apply(&mut self, u: Update) {
        match u {
            Update::Status(s) => self.status = s,
            Update::Log(line) => {
                let mut lines: Vec<&str> = self.log.lines().collect();
                lines.push(&line);
                let keep = lines.len().saturating_sub(LOG_LINES);
                self.log = lines[keep..].join("\n");
            }
            Update::Live(on) => {
                self.live = on;
                if !on {
                    stop_mic();
                }
            }
            Update::Busy(on) => self.busy = on,
            Update::Asked(q) => {
                self.question = q;
                self.has_question = true;
            }
            Update::Stopped(why) => {
                self.stopped = why;
                self.has_stopped = true;
            }
            Update::Ended(reason) => {
                self.status = reason;
                self.running = false;
                self.live = false;
                self.busy = false;
                self.has_confirm = false;
                self.has_question = false;
                *SESSION.lock().unwrap() = None;
            }
        }
        self.sync_glow();
    }

    /// The screen's edge glows while Freefall is at work: Live listening, or
    /// a task running. Connected and idle, it doesn't.
    fn sync_glow(&mut self) {
        let on = self.running && (self.live || self.busy);
        if on != self.glowing {
            self.glowing = on;
            ferrotwin_accessibility::edge_glow(on.then_some(GLOW));
        }
    }

    fn answer(&mut self, approved: bool) {
        ferrotwin_accessibility::card(None);
        if let Some(s) = SESSION.lock().unwrap().as_ref() {
            let _ = s.confirms.send(approved);
        }
        self.has_confirm = false;
    }
}
