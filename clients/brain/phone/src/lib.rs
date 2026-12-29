//! The brain on the phone (TICKETS.md #12): the planner loop of the Python
//! brain, small enough to run inside the Android app. It speaks the same
//! protocol as the devbox brain over core's in-process transport
//! (`mem_pair`), so the app's agent keeps its flow and only swaps the
//! transport. It has no HTTP client of its own: the app hands it an `Llm`.

pub mod anthropic;
pub mod context;
pub mod done;
pub mod elements;
pub mod live;
pub mod llm;
pub mod planner;
pub mod record;
pub mod safety;
pub mod wire;
pub mod words;

use std::path::PathBuf;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use freefall_client_core::transport::Transport;

pub use llm::{Image, Llm, LlmReply, LlmRequest, Usage};
pub use planner::Outcome;

/// The phone's settings, defaulting to `~/.freefall/android/claude.toml`.
#[derive(Debug, Clone)]
pub struct Config {
    pub model: String,
    pub max_tokens: u32,
    pub effort: Option<String>,
    /// The done check's model; None: `done` is taken at its word.
    pub done_model: Option<String>,
    pub done_effort: Option<String>,
    pub max_turns: u32,
    /// Task time, not counting time spent waiting on the user.
    pub max_seconds: f64,
    /// How long a turn waits for the screen to show its last action.
    pub settle: Duration,
    /// How long a task waits for the first frame.
    pub first_frame: Duration,
    pub confirm_countdown_s: f64,
    pub command_timeout: Duration,
    /// Where run records go; None: no record.
    pub runs_dir: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            model: "claude-sonnet-5-5".into(),
            max_tokens: 4000,
            effort: Some("medium".into()),
            done_model: Some("claude-haiku-5-5".into()),
            done_effort: Some("low".into()),
            max_turns: 100,
            max_seconds: 600.0,
            settle: Duration::from_secs(2),
            first_frame: Duration::from_secs(10),
            confirm_countdown_s: 60.0,
            command_timeout: Duration::from_secs(30),
            runs_dir: None,
        }
    }
}

impl Config {
    /// The provider as the run record names it.
    pub fn provider(&self) -> String {
        format!("anthropic:{}", self.model)
    }
}

/// Serve one client session until it closes: each typed request is a task.
pub fn run<T: Transport, L: Llm>(t: T, llm: L, cfg: Config) {
    let mut w = wire::Wire::new(t);
    let mut rec = record::Record::open(cfg.runs_dir.as_deref());
    let mut tasks = 0;
    loop {
        w.wait_until(Instant::now() + Duration::from_secs(3600), |w| !w.requests.is_empty());
        if w.closed {
            return;
        }
        let Some(request) = w.requests.pop_front() else {
            continue;
        };
        tasks += 1;
        w.delegated = request.delegated;
        let o = planner::Task::new(&mut w, &llm, &cfg, &mut rec, tasks, &request.text).run();
        if request.delegated {
            // What Live hears when a task it handed over ends (_watch_delegate).
            let (state, note) = match o.status.as_str() {
                "done" | "asked" => ("done", o.summary.clone()),
                _ => ("stopped", planner::failure_message(&o)),
            };
            let text: String = format!("[Freefall note] Delegated task #{tasks} ended ({state}): {note}")
                .chars()
                .take(500)
                .collect();
            w.emit(live::NOTE, serde_json::json!({ "text": text }));
        }
    }
}

/// `spawn`, with Live: `connect` opens the Gemini Live socket (the app's,
/// with its key). Without it, live.start is answered that Live is off.
pub fn spawn_with_live<T, L>(
    t: T,
    llm: L,
    cfg: Config,
    connect: Option<std::sync::Arc<dyn live::LiveConnect>>,
) -> JoinHandle<()>
where
    T: Transport + Send + 'static,
    L: Llm + Send + 'static,
{
    match connect {
        Some(c) => spawn(live::hub(t, c), llm, cfg),
        None => spawn(t, llm, cfg),
    }
}

/// `run` on its own thread.
pub fn spawn<T, L>(t: T, llm: L, cfg: Config) -> JoinHandle<()>
where
    T: Transport + Send + 'static,
    L: Llm + Send + 'static,
{
    std::thread::Builder::new()
        .name("freefall-phone-brain".into())
        .spawn(move || run(t, llm, cfg))
        .expect("spawn the phone brain thread")
}
