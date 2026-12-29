//! The phone brain against the real client core with fake OS backends, in
//! memory, with a scripted model: nothing is captured, touched or called.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freefall_client_core::fakes::{self, FakeHandles};
use freefall_client_core::privacy::{AxNode, CaptureScope, TargetBinding};
use freefall_client_core::protocol::{BrainEvent, Mode};
use freefall_client_core::safety::ConfirmPolicy;
use freefall_client_core::transport::{MemTransport, mem_pair};
use freefall_client_core::{Client, ClientConfig};
use freefall_phone_brain::{Config, Llm, LlmReply, LlmRequest, Usage};
use serde_json::Value;

const APP: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const DONE_MODEL: &str = "done-model";

type Script = Box<dyn Fn(usize, &LlmRequest) -> String + Send>;

/// A model that answers from a script: the planner's n-th call gets
/// `plan(n)`, the done check `p_true` in the structured decider's shape.
struct Fake {
    plan: Script,
    p_true: Vec<f64>,
    calls: Arc<Mutex<Vec<LlmRequest>>>,
}

impl Llm for Fake {
    /// The scripted reply, streamed a few bytes at a time (on char
    /// boundaries), as Anthropic's text deltas come.
    fn stream(&self, req: LlmRequest, on_text: &mut dyn FnMut(&str) -> bool) -> Result<LlmReply, String> {
        let whole = self.reply(req);
        let mut sent = String::new();
        let mut piece = String::new();
        for ch in whole.text.chars() {
            piece.push(ch);
            if piece.len() >= 5 {
                sent.push_str(&piece);
                if !on_text(&std::mem::take(&mut piece)) {
                    // The reader closed the stream: what came so far.
                    return Ok(LlmReply {
                        text: sent,
                        stop_reason: None,
                        ..whole
                    });
                }
            }
        }
        if !piece.is_empty() {
            on_text(&piece);
        }
        Ok(whole)
    }
}

impl Fake {
    fn reply(&self, req: LlmRequest) -> LlmReply {
        let mut calls = self.calls.lock().unwrap();
        let text = if req.model == DONE_MODEL {
            let n = calls.iter().filter(|r| r.model == DONE_MODEL).count();
            let p = self.p_true.get(n).or(self.p_true.last()).copied().unwrap_or(1.0);
            format!(r#"{{"answers":[{{"name":"report_true","type":"predicate","probability":{p}}}]}}"#)
        } else {
            let n = calls.iter().filter(|r| r.model != DONE_MODEL).count();
            (self.plan)(n, &req)
        };
        calls.push(req);
        LlmReply {
            text,
            usage: Usage {
                input: 100,
                output: 10,
                cache_read: 50,
                cache_write: 0,
            },
            stop_reason: Some("end_turn".into()),
        }
    }
}

fn button(title: &str, y: i64) -> AxNode {
    AxNode {
        role: "button".into(),
        title: Some(title.into()),
        enabled: true,
        owner: Some(APP),
        rect: [100, y, 300, 60],
        ..Default::default()
    }
}

struct Run {
    events: Vec<BrainEvent>,
    calls: Vec<LlmRequest>,
    confirms: Vec<String>,
    /// The record's lines, parsed.
    record: Vec<Value>,
    handles: FakeHandles,
}

impl Run {
    fn commands(&self) -> Vec<String> {
        let mut out = Vec::new();
        for e in &self.events {
            if let BrainEvent::Commands(b) = e {
                out.extend(b.cmds.iter().map(|c| c.line.clone()));
            }
        }
        out
    }
    fn ended(&self) -> (String, Option<String>) {
        for e in self.events.iter().rev() {
            if let BrainEvent::TaskUpdated(t) = e
                && t.state != "active"
            {
                return (t.state.clone(), t.question.clone());
            }
        }
        panic!("the task did not end: {:?}", self.events)
    }
    fn errors(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for e in &self.events {
            if let BrainEvent::Error(x) = e {
                out.push((x.code.clone(), x.message.clone()));
            }
        }
        out
    }
    fn run_done(&self) -> &Value {
        self.record
            .iter()
            .find(|r| r["type"] == "run_done")
            .expect("a run_done line")
    }
    fn user(&self, n: usize) -> &str {
        &self
            .calls
            .iter()
            .filter(|r| r.model != DONE_MODEL)
            .nth(n)
            .expect("that turn")
            .user
    }
}

struct Setup {
    task: &'static str,
    tree: Vec<AxNode>,
    plan: Script,
    p_true: Vec<f64>,
    /// The user's answer to each confirmation card.
    approve: bool,
    /// Press Stop once this many command batches came.
    stop_after: Option<usize>,
}

impl Setup {
    fn new(task: &'static str, plan: impl Fn(usize, &LlmRequest) -> String + Send + 'static) -> Setup {
        Setup {
            task,
            tree: vec![button("Wi-Fi", 100), button("Bluetooth", 200)],
            plan: Box::new(plan),
            p_true: Vec::new(),
            approve: true,
            stop_after: None,
        }
    }

    fn run(self) -> Run {
        let dir = scratch();
        let (client_end, brain_end) = mem_pair();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let llm = Fake {
            plan: self.plan,
            p_true: self.p_true.clone(),
            calls: calls.clone(),
        };
        let cfg = Config {
            done_model: (!self.p_true.is_empty()).then(|| DONE_MODEL.to_string()),
            settle: Duration::from_millis(150),
            first_frame: Duration::from_secs(2),
            confirm_countdown_s: 3.0,
            runs_dir: Some(dir.clone()),
            ..Config::default()
        };
        let brain = freefall_phone_brain::spawn(brain_end, llm, cfg);

        let (backends, handles) = fakes::backends(Some(APP));
        *handles.tree.borrow_mut() = self.tree;
        let mut ccfg = ClientConfig::new("freefall-android/0.1");
        ccfg.mode = Mode::DryRun;
        ccfg.confirm = ConfirmPolicy::Ask;
        ccfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
        let mut c: Client<MemTransport> = Client::new(ccfg, client_end, backends);
        c.start(Duration::from_secs(2)).expect("session");
        c.send_front(Some("FixtureApp".into())).unwrap();
        c.send_text(self.task).unwrap();

        let mut events = Vec::new();
        let mut confirms = Vec::new();
        let mut batches = 0;
        let mut last_frame = Instant::now() - Duration::from_secs(1);
        let deadline = Instant::now() + Duration::from_secs(30);
        'run: while Instant::now() < deadline {
            if last_frame.elapsed() >= Duration::from_millis(50) {
                c.capture_once().unwrap();
                last_frame = Instant::now();
            }
            let Some(e) = c.pump(Duration::from_millis(10)).expect("pump") else {
                continue;
            };
            match &e {
                BrainEvent::ConfirmRequest(r) => {
                    confirms.push(r.summary.clone());
                    c.answer_confirm(self.approve).unwrap();
                }
                BrainEvent::Commands(_) => {
                    batches += 1;
                    if self.stop_after == Some(batches) {
                        c.user_stop().unwrap();
                    }
                }
                BrainEvent::TaskUpdated(t) if t.state != "active" => {
                    events.push(e);
                    break 'run;
                }
                _ => {}
            }
            events.push(e);
        }
        drop(c); // closes the session: the brain thread ends
        brain.join().unwrap();
        let calls = calls.lock().unwrap().clone();
        let record = read_record(&dir);
        Run {
            events,
            calls,
            confirms,
            record,
            handles,
        }
    }
}

fn scratch() -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("freefall-phone-brain-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn read_record(dir: &PathBuf) -> Vec<Value> {
    let mut out = Vec::new();
    for f in std::fs::read_dir(dir).expect("a runs directory") {
        let text = std::fs::read_to_string(f.unwrap().path()).unwrap();
        out.extend(text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()));
    }
    let _ = std::fs::remove_dir_all(dir);
    out
}

#[test]
fn a_request_is_planned_run_and_done() {
    let run = Setup::new("turn on wifi", |n, _| match n {
        0 => "I will tap Wi-Fi.\npress #1".into(),
        _ => "done \"Wi-Fi is on\"".into(),
    })
    .run();
    assert_eq!(run.commands(), ["press #1"]);
    assert_eq!(run.ended(), ("done".into(), None));
    assert!(run.errors().is_empty(), "{:?}", run.errors());
    assert!(
        run.events
            .iter()
            .any(|e| matches!(e, BrainEvent::Say(s) if s.text == "Wi-Fi is on"))
    );
    // The model saw the screenshot, the element table and its own progress.
    let first = &run.calls[0];
    assert_eq!(first.model, "claude-sonnet-5-5");
    // A stop at </invoke> cut off the command after an empty block (TICKETS.md #21).
    assert!(first.stop_sequences.is_empty());
    assert!(first.cache_system && first.image.as_ref().is_some_and(|i| !i.bytes.is_empty()));
    assert!(first.system.contains("press #N"), "the element prompt is on");
    assert!(
        run.user(0)
            .starts_with("Task: turn on wifi\nTasks:\n#1 [active] turn on wifi\n")
    );
    assert!(
        run.user(0).contains("\n#1 button \"Wi-Fi\" @250,130\n"),
        "{}",
        run.user(0)
    );
    assert!(
        run.user(1).contains("Confirmed commands: press #1 (ok)"),
        "{}",
        run.user(1)
    );
    assert!(run.handles.acted.borrow().is_empty(), "dry-run touches nothing");

    let done = run.run_done();
    assert_eq!(done["status"], "done");
    assert_eq!(done["summary"], "Wi-Fi is on");
    assert_eq!(done["turns"], 2);
    assert_eq!(done["provider"], "anthropic:claude-sonnet-5-5");
    assert_eq!(done["effort"], "medium");
    assert_eq!(done["max_tokens"], 4000);
    assert_eq!(done["platform"], "android");
    assert_eq!(done["prompt_id"].as_str().map(str::len), Some(8));
    assert_eq!(done["usage"]["input"], 200);
    assert_eq!(done["usage"]["cache_read"], 100);
    assert_eq!(done["usage"]["cut_off"], 0);
    assert!(done["elapsed_s"].as_f64().is_some());
    let turns: Vec<&Value> = run.record.iter().filter(|r| r["type"] == "turn_done").collect();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["commands"], 1);
    assert_eq!(turns[0]["input_tokens"], 100);
    assert_eq!(turns[0]["stop_reason"], "end_turn");
}

#[test]
fn a_typed_line_runs_without_asking_even_in_a_sending_task() {
    let mut s = Setup::new("send Bob a message saying see you at 5", |n, _| match n {
        0 => "type \"see you at 5\"".into(),
        _ => "done \"typed it\"".into(),
    });
    s.approve = false;
    let run = s.run();
    assert!(run.confirms.is_empty(), "{:?}", run.confirms);
    assert_eq!(run.commands(), ["type \"see you at 5\""]);
    assert_eq!(run.ended().0, "done");
}

#[test]
fn a_no_to_a_tap_on_send_stops_the_task() {
    let mut s = Setup::new("reply to Bob", |n, _| match n {
        0 => "press #2\npress #1".into(),
        _ => "done \"did not send\"".into(),
    });
    s.tree = vec![button("Reply", 100), button("Send", 200)];
    s.approve = false;
    let run = s.run();
    assert_eq!(run.confirms, ["press #2 (button \"Send\")"]);
    assert!(run.commands().is_empty(), "nothing ran: {:?}", run.commands());
    assert_eq!(run.calls.len(), 1, "no turn after the no");
    // As the devbox session says it (dispatch.py): stopped, "{line} was denied".
    assert_eq!(run.ended().0, "stopped");
    assert_eq!(
        run.errors(),
        [("stopped".to_string(), "Task stopped: press #2 was denied".to_string())]
    );
    let done = run.run_done();
    assert_eq!(done["status"], "stopped");
    assert_eq!(done["summary"], "press #2 was denied");
}

#[test]
fn a_line_runs_as_soon_as_it_ends_in_the_reply() {
    // The no to the first line comes while the reply still streams: the
    // stream is closed there, so the second line never arrives.
    let mut s = Setup::new("reply to Bob", |_, _| "press #2\npress #1\nnote \"sent\"\n".into());
    s.tree = vec![button("Reply", 100), button("Send", 200)];
    s.approve = false;
    let run = s.run();
    assert_eq!(run.confirms, ["press #2 (button \"Send\")"]);
    let turn = run.record.iter().find(|r| r["type"] == "turn_done").unwrap();
    let text = turn["text"].as_str().unwrap();
    assert!(text.starts_with("press #2\n") && !text.contains("press #1"), "{text:?}");
    assert_eq!(turn["commands"], 1);
    assert_eq!(turn["stop_reason"], Value::Null);
    assert!(turn["ttft_ms"].as_f64().is_some(), "{turn}");
    assert_eq!(turn["input_tokens"], 100, "usage as far as it was told");
}

#[test]
fn a_no_to_ask_goes_on() {
    let mut s = Setup::new("clear my notifications", |n, _| match n {
        0 => "ask \"Clear all 12 notifications?\"".into(),
        _ => "done \"left them\"".into(),
    });
    s.approve = false;
    let run = s.run();
    assert_eq!(run.confirms, ["Clear all 12 notifications?"]);
    assert!(
        run.user(1).contains("they answered no (or no answer)"),
        "{}",
        run.user(1)
    );
    assert_eq!(run.ended().0, "done");
}

#[test]
fn a_tap_on_send_runs_when_approved() {
    let mut s = Setup::new("reply to Bob", |n, _| match n {
        0 => "press #2".into(),
        _ => "done \"sent\"".into(),
    });
    s.tree = vec![button("Reply", 100), button("Send", 200)];
    let run = s.run();
    assert_eq!(run.confirms.len(), 1);
    assert_eq!(run.commands(), ["press #2"]);
}

#[test]
fn going_round_in_circles_ends_stuck() {
    let run = Setup::new("turn on dark mode", |n, _| {
        if n % 2 == 0 { "press #1" } else { "press #2" }.into()
    })
    .run();
    assert_eq!(run.ended().0, "stopped");
    let errors = run.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].0, "stuck");
    // The closing report (the fake's next line) follows the stop.
    assert!(
        errors[0]
            .1
            .starts_with("Stopped: the same actions kept repeating without progress "),
        "{}",
        errors[0].1
    );
    let last = run.calls.last().unwrap();
    assert_eq!(last.system, freefall_phone_brain::planner::CLOSING_REPORT_PROMPT);
    // Warned once after three rounds, stuck two rounds after the warning.
    assert!(
        run.user(6).contains("You have gone round the same 2 steps 3 times"),
        "{}",
        run.user(6)
    );
    let done = run.run_done();
    assert_eq!(done["status"], "stuck");
    assert_eq!(done["turns"], 10);
}

#[test]
fn the_same_actions_again_are_skipped_then_stuck() {
    let run = Setup::new("turn on dark mode", |_, _| "press #1".into()).run();
    // After two identical turns the model is warned; the third copy is
    // skipped and the run is stuck.
    assert_eq!(run.commands(), ["press #1", "press #1"]);
    assert!(
        run.user(2).contains("You wrote exactly the same actions as last turn"),
        "{}",
        run.user(2)
    );
    assert_eq!(run.run_done()["status"], "stuck");
    assert_eq!(run.errors()[0].0, "stuck");
}

#[test]
fn the_users_stop_ends_the_task() {
    let mut s = Setup::new("turn on dark mode", |n, _| format!("wait {}", 100 + n));
    s.stop_after = Some(2);
    let run = s.run();
    assert_eq!(run.ended().0, "stopped");
    assert!(
        run.errors().is_empty(),
        "no card for the user's own stop: {:?}",
        run.errors()
    );
    let done = run.run_done();
    assert_eq!(done["status"], "cancelled");
    assert_eq!(done["summary"], "stopped before it finished");
}

#[test]
fn a_done_the_check_doubts_gets_another_turn() {
    let mut s = Setup::new("turn on wifi", |n, _| match n {
        0 => "done \"Wi-Fi is on\"".into(),
        1 => "press #1".into(),
        _ => "done \"turned Wi-Fi on\"".into(),
    });
    s.p_true = vec![0.1, 0.9];
    let run = s.run();
    assert!(run.user(1).contains("does not match (p=0.10)"), "{}", run.user(1));
    assert_eq!(run.commands(), ["press #1"]);
    assert_eq!(run.ended().0, "done");
    let check = run.calls.iter().find(|r| r.model == DONE_MODEL).unwrap();
    assert!(check.user.contains("Report: Wi-Fi is on"), "{}", check.user);
    assert!(check.user.contains("Actions it ran, in order: none"), "{}", check.user);
    assert_eq!(check.effort.as_deref(), Some("low"));
    let checks: Vec<&Value> = run.record.iter().filter(|r| r["type"] == "done_check").collect();
    assert_eq!(checks.len(), 2);
}

#[test]
fn ask_waits_for_the_answer() {
    let run = Setup::new("clear my notifications", |n, _| match n {
        0 => "ask \"Clear all 12 notifications?\"\npress #1".into(),
        _ => "done \"cleared\"".into(),
    })
    .run();
    assert_eq!(run.confirms, ["Clear all 12 notifications?"]);
    assert!(
        run.commands().is_empty(),
        "the line after ask waits: {:?}",
        run.commands()
    );
    assert!(run.user(1).contains("they answered yes"), "{}", run.user(1));
}

#[test]
fn a_reply_without_commands_is_told_so() {
    let run = Setup::new("turn on wifi", |n, _| match n {
        0 => "Let me look at the screen first.".into(),
        _ => "done \"on\"".into(),
    })
    .run();
    assert!(
        run.user(1).contains("Your last reply had no valid command lines"),
        "{}",
        run.user(1)
    );
    assert_eq!(run.ended().0, "done");
}

#[test]
fn a_say_alone_ends_the_task_asking() {
    let run = Setup::new("book a table", |_, _| "say \"For how many people?\"".into()).run();
    assert_eq!(run.ended(), ("done".into(), Some("For how many people?".into())));
    assert_eq!(run.run_done()["status"], "asked");
}

#[test]
fn a_loop_through_waits_is_still_a_loop() {
    let run = Setup::new("turn on dark mode", |n, _| {
        match n % 4 {
            0 => "press #1\nwait 800",
            1 => "press #2",
            2 => "press #1",
            _ => "press #2\nwait 500",
        }
        .into()
    })
    .run();
    assert_eq!(run.run_done()["status"], "stuck");
    assert_eq!(run.run_done()["turns"], 10);
}

#[test]
fn a_text_tool_call_runs_as_its_command_line() {
    let run = Setup::new("turn on dark mode", |n, _| {
        if n == 0 {
            "It may open a page, so I'll tap it.\n<invoke name=\"press\">\n<parameter name=\"target\">#1</parameter>\n"
                .into()
        } else {
            "done \"Dark mode is on.\"".into()
        }
    })
    .run();
    assert_eq!(run.commands()[0], "press #1");
    assert!(!run.user(1).contains("no tools here"), "{}", run.user(1));
}

#[test]
fn the_command_after_an_empty_text_tool_call_runs_and_a_copy_after_a_full_one_does_not() {
    let run = Setup::new("turn on dark mode", |n, _| match n {
        0 => "I'll tap it.\n\n<invoke name=\"press\">\n</invoke>\n\npress #1\n".into(),
        1 => "<invoke name=\"press\">\n<parameter name=\"target\">#2</parameter>\n</invoke>\n\npress #2\n</invoke>"
            .into(),
        _ => "done \"Dark mode is on.\"".into(),
    })
    .run();
    let presses: Vec<_> = run.commands().into_iter().filter(|c| c.starts_with("press")).collect();
    assert_eq!(presses, ["press #1", "press #2"]);
    assert!(!run.user(1).contains("no tools here"), "{}", run.user(1));
}

#[test]
fn a_new_question_starts_the_screen_loop_guard_over_and_a_repeated_one_does_not() {
    let steps = ["press #1", "press #2", "click 120 140", "scroll 200 400 0 100"];
    let turns = |same: bool| {
        Setup::new("change three settings, ask me first", move |n, _| match n % 5 {
            0 if same => "ask \"Go on?\"".into(),
            0 => format!("ask \"Change setting {n}?\""),
            i => steps[i - 1].into(),
        })
        .run()
        .run_done()["turns"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(turns(true), 10);
    assert!(turns(false) > 10);
}

#[test]
fn replies_with_no_commands_end_the_task() {
    let run = Setup::new("open settings", |_, _| "Let me look at this screen.".into()).run();
    let done = run.run_done();
    assert_eq!(done["status"], "stuck");
    assert_eq!(done["turns"], 5);
    assert!(done["error"].as_str().unwrap().contains("no command that could run"));
}

#[test]
fn staying_on_the_same_screen_whatever_the_steps_ends_stuck() {
    // Five different steps round and round: no cycle of 2 or 3 for the
    // action guard, but every one acts on the same screen.
    let steps = [
        "press #1",
        "press #2",
        "click 120 140",
        "scroll 200 400 0 100",
        "click 130 150",
    ];
    let run = Setup::new("turn off auto-rotate", move |n, _| steps[n % steps.len()].into()).run();
    assert!(
        run.user(6).contains("Your last 6 turns stayed on the same screen"),
        "{}",
        run.user(6)
    );
    let done = run.run_done();
    assert_eq!(done["status"], "stuck");
    assert_eq!(done["turns"], 10);
}

#[test]
fn typing_the_same_text_a_third_time_gets_one_hint() {
    // Instacart, 2026-12-28: it searched, went back and searched again.
    let run = Setup::new("find bouillon", |n, _| match n {
        5 => "done \"Found it.\"".into(),
        n => format!("type \"bouillon\"\nclick {} 140", 110 + n * 10),
    })
    .run();
    let hinted = |n: usize| run.user(n).contains("typed the same text 3 times");
    assert_eq!((1..5).map(hinted).collect::<Vec<_>>(), [false, false, true, false]);
}
