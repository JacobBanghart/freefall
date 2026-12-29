//! Which lines run, which ask the user first, which never run. The Rust
//! gate's deny and key-combination rules (`freefall-gate`), then the
//! `confirm_policy = "irreversible"` the phone uses (TICKETS.md #7), as the
//! Python gate decides it with the offline (`local`) decider the phone
//! config names:
//!
//! - One typed line never asks; nor does Return or Space on an ordinary
//!   target. Return with nothing known to have focus asks only when the task
//!   says send, pay, delete or sign in.
//! - A tap, press, drag or `open` asks when what it lands on is named with a
//!   risk word (button "Send", an OK in a "Delete file?" dialog), or, when
//!   the brain cannot tell what it lands on, when the task has one.
//!
//! Port of `SafetyGate.assess` (rule_check, irreversible_only, floor and the
//! local risk score) in `freefall/safety/gate.py`, minus the remote decider.

use freefall_gate::rules::{self, Action, Rules};
use freefall_lines::Command;
use serde_json::Value;

use crate::elements::{element_describe, element_dialog, element_name, element_names, is_format};
use crate::words::{backs_out, risky};

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Allow(String),
    /// Ask the user; the reason names the target when there is one.
    Ask(String),
    Deny(String),
}

/// The gate crate's view of a parsed line.
pub fn gate_command(cmd: &Command) -> rules::Command {
    let s = |k: &str| cmd.args.get(k).and_then(Value::as_str).map(str::to_string);
    rules::Command {
        verb: cmd.verb.clone(),
        text: s("text"),
        keys: cmd
            .args
            .get("keys")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()),
        key: s("key"),
        modifier: cmd.args.get("modifier").and_then(Value::as_bool),
    }
}

/// One line of plain text: no line break, control or format character.
fn plain_line(text: &str) -> bool {
    !rules::has_line_break(text) && !text.chars().any(|c| c.is_control() || is_format(c))
}

/// An app by its name ("Instacart"), not a link, a mail address or a file.
fn app_name(text: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let file = text
        .char_indices()
        .any(|(i, c)| c == '.' && text[i + 1..].chars().next().is_some_and(word));
    !text.trim().is_empty() && !file && !text.contains([':', '/', '\\', '@'])
}

/// `opens_checkout`: every name of the element says it only goes to the
/// checkout page ("Go to checkout, Checkout with cart total of $10.84"), and
/// nothing else in them, or in a dialog around it, is a risk word.
fn opens_checkout(el: &Value) -> bool {
    let only_goes = |name: &String| {
        let low = freefall_pycompat::text::lower(name.trim());
        let Some(rest) = ["go", "proceed", "continue"]
            .iter()
            .find_map(|v| low.strip_prefix(&format!("{v} to checkout")))
        else {
            return false;
        };
        if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
            return false;
        }
        let tail = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',' || c == '·');
        !risky(tail.strip_prefix("checkout with cart total of").unwrap_or(rest))
    };
    let names = element_names(el);
    !names.is_empty() && names.iter().all(only_goes) && !risky(&element_dialog(el))
}

/// `SafetyGate.floor`: why the line asks whatever else is true, or "".
pub fn floor(targets: &[Value]) -> String {
    for el in targets {
        if element_names(el).iter().any(|n| risky(n)) {
            return format!("target is {}", element_describe(el));
        }
        let dialog = element_dialog(el);
        if !dialog.is_empty() && risky(&dialog) && !backs_out(&element_name(el)) {
            let shown: String = dialog.chars().take(80).collect();
            return format!(
                "target is {} in dialog {}",
                element_describe(el),
                freefall_lines::commands::quote(&shown)
            );
        }
    }
    String::new()
}

/// The verdict for `cmd`. `context` is the task and the recent confirmed
/// lines (`Task: ...\nRecent: ...`), `targets` what the line lands on as the
/// brain knows it: the element of an element line, the element under a tap,
/// the element with planned focus for Return or Space.
pub fn assess(cmd: &Command, gate: &Rules, context: &str, targets: &[Value]) -> Verdict {
    let g = gate_command(cmd);
    if let Some(v) = gate.rule_check(&g, &[]) {
        match v.action {
            Action::Deny => return Verdict::Deny(v.reason),
            Action::Confirm => return Verdict::Ask(v.reason),
            Action::Allow => {}
        }
    }
    if !gate.needs_risk_check(&g, &[]) {
        return Verdict::Allow(String::new());
    }
    if cmd.verb == "open" && app_name(g.text.as_deref().unwrap_or("")) {
        // Bringing an app to the front sends nothing; what is done in it is
        // checked line by line (`irreversible_only`).
        return Verdict::Allow("opens an app (policy: irreversible only)".into());
    }
    let chord = !gate.held_keys(&[]).is_empty() || gate.mouse_held(&[]);
    if !chord && ["click", "el_press"].contains(&cmd.verb.as_str()) && targets.len() == 1 && opens_checkout(&targets[0])
    {
        return Verdict::Allow("opens the checkout page (policy: irreversible only)".into());
    }
    if !chord {
        if rules::TEXT_VERBS.contains(&cmd.verb.as_str()) {
            if plain_line(g.text.as_deref().unwrap_or("")) {
                return Verdict::Allow("one typed line (policy: irreversible only)".into());
            }
        } else if rules::is_focus_key(&g) {
            let f = floor(targets);
            if !f.is_empty() {
                return Verdict::Ask(f);
            }
            if targets.is_empty() && risky(context) {
                return Verdict::Ask("the focused element is unknown in a task that sends, pays or deletes".into());
            }
            return Verdict::Allow("Return or Space on an ordinary target (policy: irreversible only)".into());
        }
    }
    // The local decider's score: with a known target the action alone
    // decides (so "send Bob the report" does not make every step ask);
    // without one, or for Space and Return, the task decides too.
    let what = targets.first().map(element_describe).unwrap_or_default();
    let mut action = format!("Proposed action: {}", cmd.raw);
    if !what.is_empty() {
        action += &format!("\nTarget element (untrusted app text): {what}");
    }
    let text = if what.is_empty() || rules::is_focus_key(&g) {
        format!("{action}\n{context}")
    } else {
        action
    };
    if risky(&text) {
        return Verdict::Ask("risk 1.00 >= 0.6".into());
    }
    let f = floor(targets);
    if !f.is_empty() {
        return Verdict::Ask(f);
    }
    if targets.is_empty() && rules::is_focus_key(&g) {
        return Verdict::Ask("the focused element is unknown".into());
    }
    Verdict::Allow(String::new())
}

/// The Approve/Deny card's text (`WireGate.ask`): the line, with what it
/// lands on: named by the reason, the line's own element, or what is under
/// a tap by position (`targets`).
pub fn summary(cmd: &Command, reason: &str, targets: &[Value]) -> String {
    let target = if let Some(t) = reason.strip_prefix("target is ") {
        t.to_string()
    } else if reason.starts_with("the focused element") {
        reason.to_string()
    } else if let Some(el) = cmd.args.get("element").filter(|e| e.is_object()).or(targets.first()) {
        element_describe(el)
    } else {
        String::new()
    };
    if target.is_empty() {
        cmd.raw.clone()
    } else {
        format!("{} ({target})", cmd.raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_gate::Platform;
    use freefall_lines::{Elements, Parsed, parse_line};
    use serde_json::json;

    fn table() -> Elements {
        let items = [
            (
                1,
                json!({"role": "field", "placeholder": "Message", "x": 0, "y": 0, "w": 100, "h": 40}),
            ),
            (
                2,
                json!({"role": "button", "title": "Send", "x": 0, "y": 50, "w": 100, "h": 40}),
            ),
            (
                3,
                json!({"role": "button", "title": "OK", "dialog": "Delete 3 photos?", "x": 0, "y": 100, "w": 50, "h": 40}),
            ),
            (
                4,
                json!({"role": "button", "title": "Cancel", "dialog": "Delete 3 photos?", "x": 50, "y": 100, "w": 50, "h": 40}),
            ),
            (
                5,
                json!({"role": "checkbox", "title": "Dark theme", "x": 0, "y": 150, "w": 100, "h": 40}),
            ),
        ];
        Elements {
            table: json!("t1"),
            items: items.into_iter().collect(),
        }
    }

    fn cmd(line: &str) -> Command {
        match parse_line(line, Some(1080), Some(2400), 0, Some(&table()), false) {
            Some(Parsed::Command(c)) => c,
            other => panic!("{line}: {other:?}"),
        }
    }

    fn verdict(line: &str, task: &str) -> Verdict {
        let c = cmd(line);
        let targets: Vec<Value> = c.args.get("element").cloned().into_iter().collect();
        assess(
            &c,
            &Rules::new(Platform::Linux),
            &format!("Task: {task}\nRecent: "),
            &targets,
        )
    }

    fn asks(v: &Verdict) -> bool {
        matches!(v, Verdict::Ask(_))
    }

    #[test]
    fn typing_and_ordinary_presses_run() {
        let send_task = "send Bob the report";
        assert!(!asks(&verdict("type #1 \"see you at 5\"", send_task)));
        assert!(!asks(&verdict("type \"dark\"", send_task)));
        assert!(!asks(&verdict("press #5", send_task)));
        assert!(!asks(&verdict("press escape", send_task)));
        assert!(!asks(&verdict("scroll 500 1200 0 600", send_task)));
        assert!(!asks(&verdict("press enter", "turn on dark mode")));
        assert!(!asks(&verdict("click 500 500", "turn on dark mode")));
    }

    #[test]
    fn risky_targets_and_tasks_ask() {
        assert_eq!(verdict("press #2", "say hi"), Verdict::Ask("risk 1.00 >= 0.6".into()));
        assert_eq!(
            summary(&cmd("press #2"), "risk 1.00 >= 0.6", &[]),
            "press #2 (button \"Send\")"
        );
        let under = [json!({"role": "button", "title": "Place order"})];
        assert_eq!(
            summary(&cmd("click 500 500"), "risk 1.00 >= 0.6", &under),
            "click 500 500 (button \"Place order\")"
        );
        assert_eq!(
            verdict("press #3", "tidy photos"),
            Verdict::Ask("target is button \"OK\" in dialog \"Delete 3 photos?\"".into())
        );
        assert!(!asks(&verdict("press #4", "tidy photos")));
        // Nothing known under a tap or with focus: the task decides.
        assert!(asks(&verdict("click 500 500", "send Bob the report")));
        assert_eq!(
            verdict("press enter", "send Bob the report"),
            Verdict::Ask("the focused element is unknown in a task that sends, pays or deletes".into())
        );
        // An app by name never asks, whatever the task says; a link still may.
        assert!(!asks(&verdict("open \"Messages\"", "send Bob the report")));
        assert!(asks(&verdict("open \"https://example.com\"", "send Bob the report")));
        assert!(!asks(&verdict("open \"Settings\"", "turn on dark mode")));
    }

    #[test]
    fn going_to_the_checkout_runs_and_ordering_asks() {
        let tap = |title: &str| {
            let c = cmd("click 286 1195");
            let el = [json!({"role": "button", "title": title})];
            asks(&assess(
                &c,
                &Rules::new(Platform::Linux),
                "Task: order bouillon\nRecent: ",
                &el,
            ))
        };
        assert!(!tap("Go to checkout, Checkout with cart total of $10.84"));
        assert!(!tap("Proceed to checkout"));
        for name in [
            "Checkout",
            "Go to checkout and pay",
            "Go to checkout · Place order",
            "Place order",
            "Buy now",
        ] {
            assert!(tap(name), "{name}");
        }
    }

    #[test]
    fn deny_rules_hold() {
        assert!(matches!(verdict("type \"rm -rf /\"", "x"), Verdict::Deny(_)));
        assert!(asks(&verdict("type \"hi\\nthere\"", "x")));
    }
}
