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
pub mod voice;

use agent::{Cmd, Settings, Update};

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
    // The accessibility button (on top of every app) is the Stop control.
    ferrotwin_accessibility::on_button(|| {
        log::info!("freefall: accessibility button: stop");
        stop_session();
    });
    ferrotwin_microphone::on_foreground(|e| {
        if let ForegroundEvent::Stopped { by_user: true } = e {
            log::info!("freefall: notification Stop");
            stop_session();
        }
    });
}

/// `freefall.json` in the app's files directory (put there with `adb shell
/// run-as` on a debug build), for repeatable emulator runs:
/// `{"brain": "...", "package": "...", "mode": "dry-run", "request": "...",
/// "autostart": true, "live": false, "recording": "request.wav", "provider": "...",
/// "speak": true, "token": "..."}`. The token stays in the app's private files.
fn read_config() -> Option<Value> {
    let path = ferrotwin::platform::data_dir().join("freefall.json");
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text)
        .map_err(|e| log::warn!("freefall: freefall.json: {e}"))
        .ok()
}

/// Shows (or with "" clears) a confirmation the session waits on.
pub(crate) fn show_confirm(summary: &str) {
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
    if let Some(s) = SESSION.lock().unwrap().as_ref() {
        let _ = s.confirms.send(false);
        let _ = s.cmds.send(Cmd::Stop);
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
        while let Some(event) = stream.recv() {
            match event {
                MicEvent::Frame(pcm) => {
                    if cmds.send(Cmd::Audio(up.push(&pcm))).is_err() {
                        break;
                    }
                }
                MicEvent::Started { route } => log::info!("freefall: microphone on ({route:?})"),
                MicEvent::Silenced(true) => log::warn!("freefall: Android silenced the microphone"),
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
        brain: String,
        /// The bound app's package, e.g. com.android.settings.
        app_package: String,
        mode: u32,
        request: String,
        running: bool,
        live: bool,
        has_confirm: bool,
        confirm: String,
        log: String,
        /// From freefall.json: a recording played into Live instead of the microphone.
        recording: String,
        /// From freefall.json: a request the phone's text to speech says into Live.
        spoken_request: String,
        provider: String,
        /// From freefall.json `"speak": false`: Live answers in text only.
        silent: bool,
        /// From freefall.json `"token"`: the brain's session token, for a brain at a
        /// Tailscale address. Not shown on screen (no field types it in yet).
        token: String,
        autostart_request: String,
        autostart_live: bool,
        configured: bool,
    }

    impl Home {
        fn load(&mut self) {
            // freefall.json, once: the screen's state starts when it first shows.
            if !self.configured {
                self.configured = true;
                if let Some(cfg) = read_config() {
                    self.apply_config(&cfg);
                }
            }
            if self.brain.is_empty() {
                self.brain = DEFAULT_BRAIN_URL.into();
            }
            if self.app_package.is_empty() {
                self.app_package = "com.android.settings".into();
            }
            self.refresh_status(ferrotwin_accessibility::enabled());
        }

        fn turn_on_accessibility(&mut self) {
            ferrotwin_accessibility::open_settings();
        }

        fn connect(&mut self) {
            if self.running {
                return;
            }
            if !ferrotwin_accessibility::enabled() {
                self.status = "Turn on Freefall in Settings › Accessibility first".into();
                return;
            }
            let package = self.app_package.trim().to_string();
            let label = ferrotwin_apps::label(&package).unwrap_or_else(|| package.clone());
            // Android reads and captures only this app (and Freefall's own windows).
            ferrotwin_accessibility::set_readable(vec![package.clone()]);
            let settings = Settings {
                brain: self.brain.trim().to_string(),
                package,
                label,
                mode: MODES[self.mode.min(2) as usize],
                live_provider: (!self.provider.is_empty()).then(|| self.provider.clone()),
                speak: !self.silent,
                token: (!self.token.is_empty()).then(|| self.token.clone()),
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
            if send(Cmd::Text(text)) {
                self.request.clear();
            } else {
                self.status = "Connect first".into();
            }
        }

        fn toggle_live(&mut self) {
            if !self.running {
                self.status = "Connect first".into();
                return;
            }
            if self.live {
                stop_mic();
                send(Cmd::LiveStop);
                return;
            }
            if !send(Cmd::LiveStart) {
                return;
            }
            let cmds = SESSION.lock().unwrap().as_ref().map(|s| s.cmds.clone());
            let Some(cmds) = cmds else { return };
            if !self.recording.is_empty() {
                let path = ferrotwin::platform::data_dir().join(&self.recording);
                play_wav(path, cmds);
                self.status = format!("Live: playing {}", self.recording);
                return;
            }
            if !self.spoken_request.is_empty() {
                // The phone's own text to speech says the request into a file,
                // which then plays into Live as if spoken (emulator tests).
                let path = ferrotwin::platform::data_dir().join("spoken-request.wav");
                let file = path.display().to_string();
                ferrotwin_speech::synthesize_to_file(&self.spoken_request, &file, Some("en-US"), move |end| {
                    log::info!("freefall: spoken request synthesized: {end:?}");
                    play_wav(path, cmds);
                });
                self.status = "Live: saying the request".into();
                return;
            }
            if ferrotwin_microphone::permission() != MicPermission::Granted {
                ferrotwin_microphone::request_permission(|p| {
                    log::info!("freefall: microphone permission {p:?}");
                });
                self.status = "Allow the microphone, then start Live again".into();
                send(Cmd::LiveStop);
                return;
            }
            ferrotwin_microphone::start_foreground(ForegroundNotice {
                title: "Freefall is listening".into(),
                text: "Live mode hears you and sees the app you chose".into(),
                stop_label: "Stop".into(),
                channel_name: "Live mode".into(),
            });
            start_mic(cmds);
        }

        fn stop(&mut self) {
            stop_session();
        }

        fn disconnect(&mut self) {
            stop_mic();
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
                if !accessibility_on {
                    Button("Turn on accessibility", action: turn_on_accessibility, id: "accessibility")
                }
                TextField(brain, placeholder: "Brain (ws://127.0.0.1:8765/v1/session)", id: "brain")
                TextField(app_package, placeholder: "App package, e.g. com.android.settings", id: "package")
                Segmented(bind: mode, options: ["Dry run", "Background", "Drive"], label: "Mode", id: "mode")
                Row(gap: sm) {
                    Button("Connect", action: connect, id: "connect")
                    Button("Disconnect", action: disconnect, style: plain, id: "disconnect")
                    Button("Stop", action: stop, style: destructive, id: "stop")
                }
                Row(gap: sm) {
                    TextField(request, placeholder: "Ask Freefall", on_submit: send_request, id: "request")
                    Button("Send", action: send_request, id: "send")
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
    fn refresh_status(&mut self, up: bool) {
        self.accessibility_on = up;
        if !self.running {
            self.status = if up {
                "Ready".into()
            } else {
                "Accessibility is off".into()
            };
        }
        // An autostart from freefall.json waits for the service.
        if up && !self.running && (!self.autostart_request.is_empty() || self.autostart_live) {
            let request = std::mem::take(&mut self.autostart_request);
            let live = std::mem::take(&mut self.autostart_live);
            self.connect();
            if !request.is_empty() {
                std::thread::spawn(move || {
                    // After session.created and the app's launch.
                    std::thread::sleep(Duration::from_secs(4));
                    send(Cmd::Text(request));
                });
            }
            if live {
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(4));
                    HomeModel::shared().update(|h| h.toggle_live());
                });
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
        if let Some(m) = s("mode").and_then(|m| Mode::parse(&m)) {
            self.mode = MODES.iter().position(|x| *x == m).unwrap_or(0) as u32;
        }
        self.recording = s("recording").unwrap_or_default();
        self.spoken_request = s("spoken_request").unwrap_or_default();
        self.provider = s("provider").unwrap_or_default();
        self.silent = cfg.get("speak").and_then(Value::as_bool) == Some(false);
        self.token = s("token").unwrap_or_default();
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
            Update::Ended(reason) => {
                self.status = reason;
                self.running = false;
                self.live = false;
                self.has_confirm = false;
                *SESSION.lock().unwrap() = None;
            }
        }
    }

    fn answer(&mut self, approved: bool) {
        if let Some(s) = SESSION.lock().unwrap().as_ref() {
            let _ = s.confirms.send(approved);
        }
        self.has_confirm = false;
    }
}
