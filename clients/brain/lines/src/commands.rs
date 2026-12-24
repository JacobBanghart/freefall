//! The line grammar: one command per line, parsed as soon as its newline
//! arrives. Port of `freefall/commands.py` (parse_line, LineParser, the
//! 0-1000 grid), output for output: the same Command or Rejected, the same
//! canonical line, the same reason text (`tests/parity.rs`).
//!
//! Args stay a JSON map, as in Python's `Command.args`, so the brain's later
//! phases and the parity fixture read them the same way.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use freefall_pycompat::pattern::Flags;
use freefall_pycompat::re::{PyRe, group};
use freefall_pycompat::text::{self, is_printable, len, lower, prefix, repr, round, strip, suffix};
use serde_json::{Map, Value, json};

use crate::draw;
use crate::keys::{is_modifier, normalize_key, parse_combo};
use crate::links::link_error;

pub const VERBS: &[&str] = &[
    "move", "click", "double", "drag", "scroll", "type", "press", "hold", "release", "wait", "inspect", "say", "done",
    "task", "note", "point", "focus", "open", "ink", "copy", "ask",
];
pub const VERB_ALIASES: &[(&str, &str)] = &[
    ("doubleclick", "double"),
    ("double_click", "double"),
    ("dblclick", "double"),
    ("rightclick", "click"),
    ("right_click", "click"),
    ("mouse_move", "move"),
    ("hover", "move"),
    ("key", "press"),
    ("hotkey", "press"),
    ("keypress", "press"),
    ("sleep", "wait"),
    ("finish", "done"),
    ("write", "type"),
];
pub const ELEMENT_VERBS: &[&str] = &["el_press", "el_type", "el_focus"];
pub const POINTER: &[&str] = &["move", "click", "double", "drag", "scroll", "inspect"];
pub const RECT_VERBS: &[&str] = &["inspect", "highlight", "copy"];
pub const STRING_VERBS: &[&str] = &["type", "say", "done", "note", "point", "open", "ask"];
pub const MAX_WAIT_MS: i64 = 10_000;
pub const MIN_COPY_PX: i64 = 8;
pub const MAX_TYPE_CHARS: usize = 2_000;
pub const MAX_POINT_CHARS: usize = 200;
pub const MAX_OPEN_CHARS: usize = 200;
pub const MAX_ASK_CHARS: usize = 300;
pub const MAX_LABEL_CHARS: usize = 120;
pub const MAX_ELEMENT_ID: i64 = 100_000;
pub const GRID: i64 = 1000;
pub const NAME_KEYS: &[&str] = &["title", "label", "placeholder", "help", "id"];

/// Every verb the parser knows, drawing verbs included.
pub fn is_verb(v: &str) -> bool {
    VERBS.contains(&v) || draw::is_draw_verb(v)
}

/// `VERB_ALIASES`: the command aliases, then the drawing aliases (`rect` ...).
fn alias(v: &str) -> String {
    VERB_ALIASES
        .iter()
        .find(|(a, _)| *a == v)
        .map_or_else(|| draw::alias(v), |(_, b)| b.to_string())
}

pub fn is_coord_verb(v: &str) -> bool {
    POINTER.contains(&v) || ["point_at", "circle", "arrow", "highlight", "copy"].contains(&v)
}

/// The element table the model was shown this turn: `table` is its id
/// (null for a plain map), `items` the elements by number.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Elements {
    pub table: Value,
    pub items: BTreeMap<i64, Value>,
}

impl Elements {
    pub fn get(&self, n: i64) -> Option<&Value> {
        self.items.get(&n)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    pub verb: String,
    pub args: Map<String, Value>,
    pub raw: String,
    pub index: i64,
    /// The line as the model wrote it, when `raw` was rewritten.
    pub source: Option<String>,
}

impl Command {
    pub fn new(verb: &str, args: Map<String, Value>, raw: &str, index: i64) -> Command {
        Command {
            verb: verb.into(),
            args,
            raw: raw.into(),
            index,
            source: None,
        }
    }

    pub fn as_written(&self) -> &str {
        self.source.as_deref().unwrap_or(&self.raw)
    }

    pub fn int(&self, k: &str) -> i64 {
        self.args.get(k).and_then(Value::as_i64).unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rejected {
    pub raw: String,
    pub reason: String,
    pub index: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    Command(Command),
    Rejected(Rejected),
}

impl Parsed {
    /// The shape the parity fixture uses for Python's result.
    pub fn to_json(&self) -> Value {
        match self {
            Parsed::Command(c) => json!({
                "verb": c.verb, "args": Value::Object(c.args.clone()), "raw": c.raw,
                "index": c.index, "source": c.source,
            }),
            Parsed::Rejected(r) => json!({"rejected": true, "raw": r.raw, "reason": r.reason, "index": r.index}),
        }
    }
}

pub(crate) fn rejected(raw: &str, reason: impl Into<String>, index: i64) -> Option<Parsed> {
    Some(Parsed::Rejected(Rejected {
        raw: raw.into(),
        reason: reason.into(),
        index,
    }))
}

macro_rules! args {
    ($($k:expr => $v:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut m = Map::new();
        $(m.insert($k.to_string(), json!($v));)*
        m
    }};
}
pub(crate) use args;

pub(crate) struct Res {
    pub prefix: PyRe,
    pub call: PyRe,
    pub verb: PyRe,
    pub num: PyRe,
    pub element: PyRe,
    pub point: PyRe,
    pub sep: PyRe,
    pub click_count: PyRe,
    pub task_id: PyRe,
    pub fence_tag: PyRe,
}

const NUM: &str = r"-?\d+(?:\.\d+)?";

pub(crate) fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| {
        let dotall = Flags {
            dotall: true,
            ..Flags::default()
        };
        Res {
            prefix: PyRe::plain(r"^\s*(?:[-*•>]+\s*|\d+[.)]\s+|`+)?"),
            call: PyRe::plain(r"^([A-Za-z_]+)\((.*)\)\s*;?$"),
            verb: PyRe::plain(r"([A-Za-z_]+)\b(.*)$"),
            num: PyRe::plain(NUM),
            element: PyRe::new(r"#(\d{1,6})\b(.*)$", dotall),
            point: PyRe::new(&format!(r"({NUM})[\s,]+({NUM})(.*)$"), dotall),
            sep: PyRe::plain(r"[\s,]+"),
            click_count: PyRe::plain(r"x[1-3]"),
            task_id: PyRe::plain(r"[0-9]{1,18}"),
            fence_tag: PyRe::plain(r"[A-Za-z0-9_-]+"),
        }
    })
}

/// Double-quoted, with the escapes `unquote` (and the Swift parser) read.
pub fn quote(text: &str) -> String {
    let s = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\t', "\\t");
    format!("\"{s}\"")
}

fn quoted(s: &str) -> bool {
    let c: Vec<char> = s.chars().collect();
    c.len() >= 2 && (c[0] == '"' || c[0] == '\'') && c[c.len() - 1] == c[0]
}

/// `_unquote`: strip, then drop matching quotes and read the escapes.
pub fn unquote(text: &str) -> String {
    let s = strip(text);
    if !quoted(s) {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let inner = &chars[1..chars.len() - 1];
    let mut out = String::new();
    let mut i = 0;
    while i < inner.len() {
        let ch = inner[i];
        if ch == '\\' && i + 1 < inner.len() {
            match inner[i + 1] {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\'' => out.push('\''),
                '\\' => out.push('\\'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
            i += 2;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

/// True when `text` opens a quote that never closes (a cut-off line).
fn unterminated_quote(text: &str) -> bool {
    let s: Vec<char> = strip(text).chars().collect();
    if s.is_empty() || !(s[0] == '"' || s[0] == '\'') {
        return false;
    }
    let mut i = 1;
    while i < s.len() {
        if s[i] == '\\' {
            i += 2;
            continue;
        }
        if s[i] == s[0] {
            return false;
        }
        i += 1;
    }
    true
}

fn clean(line: &str) -> String {
    let s: String = line
        .chars()
        .map(|c| match c {
            '“' | '”' | '„' => '"',
            '‘' | '’' => '\'',
            c => c,
        })
        .collect();
    let r = res();
    let s = strip(&s).to_string();
    let s = r.prefix.sub(&s, 1, |_| String::new());
    let s = strip(s.trim_end_matches('`')).to_string();
    // click(10, 20) / click 10,20 -> click 10 20
    r.call.sub(&s, 0, |c| format!("{} {}", group(c, 1), group(c, 2)))
}

/// A number token: `float()` then `round()`, within a 32-bit int, or None.
pub(crate) fn number(t: &str) -> Option<i64> {
    if !res().num.is_full(t) {
        return None;
    }
    let v = text::float(t)?;
    if !(-(2f64.powi(31))..=2f64.powi(31) - 1.0).contains(&v) {
        return None;
    }
    Some(round(v))
}

fn nums(tokens: &[&str], n: usize) -> Option<Vec<i64>> {
    if tokens.len() < n {
        return None;
    }
    tokens[..n].iter().map(|t| number(t)).collect()
}

fn starts_with_num(s: &str) -> bool {
    res().num.match_(s).is_some()
}

/// An optional quoted label after a point: "" when absent, None when the
/// tail is not one short quoted string.
fn label(tail: &str) -> Option<String> {
    let mut tail = strip(tail);
    if let Some(t) = tail.strip_prefix(':') {
        tail = strip(t);
    }
    if tail.is_empty() {
        return Some(String::new());
    }
    if !quoted(tail) {
        return None;
    }
    let text = text::squash(&unquote(tail));
    if len(&text) > MAX_LABEL_CHARS || !is_printable(&text) {
        return None;
    }
    Some(text)
}

/// The element's visible name: title, label, placeholder, help, then id.
pub fn element_name(el: &Value) -> String {
    for k in NAME_KEYS {
        if let Some(Value::String(v)) = el.get(*k) {
            let v = strip(v);
            if !v.is_empty() {
                return v.to_string();
            }
        }
    }
    String::new()
}

fn first_upper(word: &str) -> bool {
    word.chars().next().is_some_and(|c| c.is_ascii_uppercase())
}

#[allow(clippy::too_many_arguments)]
fn element_line(
    verb: &str,
    verb_raw: &str,
    verb_word: &str,
    rest: &str,
    raw: &str,
    index: i64,
    elements: Option<&Elements>,
) -> Option<Parsed> {
    let bad = |reason: String| rejected(raw, reason, index);
    let Some(m) = res().element.match_(rest) else {
        return if first_upper(verb_word) {
            None
        } else {
            bad(format!("{verb} needs #N (an element id from the table)"))
        };
    };
    let n = text::int(group(&m, 1))?;
    let tail = strip(group(&m, 2));
    if !(1..=MAX_ELEMENT_ID).contains(&n) {
        return bad(format!("no element #{n} in the table"));
    }
    let mut text_arg = None;
    let mut point_label = None;
    let kind;
    if verb == "point" {
        match label(tail) {
            Some(l) => point_label = Some(l),
            None => return bad("point #N takes an optional quoted label: point #N \"label\"".into()),
        }
        kind = "el_point";
    } else if verb == "press" || verb == "click" {
        if verb_raw == "rightclick" || verb_raw == "right_click" || !tail.is_empty() {
            return bad("press #N takes no options; use coordinates for right or multiple clicks".into());
        }
        kind = "el_press";
    } else if verb == "focus" {
        if !tail.is_empty() {
            return bad("focus #N takes no options".into());
        }
        kind = "el_focus";
    } else {
        let mut tail = tail;
        if let Some(t) = tail.strip_prefix(':') {
            tail = strip(t);
        }
        if !quoted(tail) {
            return bad("type #N needs quoted text: type #N \"text\"".into());
        }
        let t = unquote(tail);
        if t.is_empty() {
            return bad("type needs text".into());
        }
        if len(&t) > MAX_TYPE_CHARS {
            return bad(format!("type text longer than {MAX_TYPE_CHARS} chars"));
        }
        text_arg = Some(t);
        kind = "el_type";
    }
    let Some(elements) = elements else {
        return bad("no element table this turn; use coordinates".into());
    };
    let el = match elements.get(n) {
        Some(el @ Value::Object(_)) => el.clone(),
        _ => return bad(format!("no element #{n} in the table")),
    };
    if kind != "el_focus" && kind != "el_point" && el.get("enabled") == Some(&Value::Bool(false)) {
        return bad(format!("element #{n} is disabled"));
    }
    let mut a = args! {"el" => n, "element" => el.clone(), "table" => elements.table.clone()};
    let line = if kind == "el_point" {
        let l = point_label.unwrap_or_default();
        let shown = if l.is_empty() {
            prefix(&element_name(&el), MAX_LABEL_CHARS).to_string()
        } else {
            l.clone()
        };
        a.insert("label".into(), json!(shown));
        format!("point #{n}")
            + &if l.is_empty() {
                String::new()
            } else {
                format!(" {}", quote(&l))
            }
    } else if let Some(t) = text_arg {
        let line = format!("type #{n} {}", quote(&t));
        a.insert("text".into(), json!(t));
        line
    } else {
        format!("{} #{n}", if kind == "el_focus" { "focus" } else { "press" })
    };
    let mut cmd = Command::new(kind, a, &line, index);
    if raw != line {
        cmd.source = Some(raw.into());
    }
    Some(Parsed::Command(cmd))
}

/// The screenshot bounds a point must fall in (None: any non-negative point).
#[derive(Debug, Clone, Copy)]
pub struct Bounds {
    pub width: Option<i64>,
    pub height: Option<i64>,
}

impl Bounds {
    pub fn contains(&self, x: i64, y: i64) -> bool {
        match (self.width, self.height) {
            (Some(w), Some(h)) => 0 <= x && x < w && 0 <= y && y < h,
            _ => x >= 0 && y >= 0,
        }
    }
}

/// Parse one line: None for blank lines and prose. `elements`: the table
/// the model was shown this turn; without it element lines are rejected.
/// `windows_keys`: the brain reads key names as on Windows.
pub fn parse_line(
    line: &str,
    width: Option<i64>,
    height: Option<i64>,
    index: i64,
    elements: Option<&Elements>,
    windows_keys: bool,
) -> Option<Parsed> {
    let r = res();
    let s = clean(line);
    if s.is_empty() || s.starts_with('#') || s.starts_with("//") {
        return None;
    }
    let m = r.verb.match_(&s)?;
    let verb_word = group(&m, 1).to_string();
    let verb_raw = verb_word.to_ascii_lowercase();
    let mut verb = alias(&verb_raw);
    let mut rest = strip(group(&m, 2)).to_string();
    if !VERBS.contains(&verb.as_str()) && !draw::is_draw_verb(&verb) {
        return None;
    }
    let raw = s.as_str();
    let bad = |reason: String| rejected(raw, reason, index);
    let bounds = Bounds { width, height };

    if verb == "ink" {
        let sub = r.verb.match_(&rest);
        let sub_verb = match &sub {
            Some(c) => draw::alias(&lower(group(c, 1))),
            None => String::new(),
        };
        if !draw::is_draw_verb(&sub_verb) {
            return if first_upper(&verb_word) {
                None
            } else {
                bad("ink needs a shape: box, circle, arrow, line, pen, clear...".into())
            };
        }
        let new_rest = strip(group(sub.as_ref().unwrap(), 2)).to_string();
        verb = sub_verb;
        rest = new_rest;
    }

    if verb == "focus" || (["press", "click", "type", "point"].contains(&verb.as_str()) && rest.starts_with('#')) {
        return element_line(&verb, &verb_raw, &verb_word, &rest, raw, index, elements);
    }

    if verb == "point" && starts_with_num(&rest) {
        let pm = r.point.match_(&rest);
        let xy = pm.as_ref().and_then(|c| nums(&[group(c, 1), group(c, 2)], 2));
        let Some(xy) = xy else {
            return bad("point needs X Y: point X Y \"label\"".into());
        };
        if !bounds.contains(xy[0], xy[1]) {
            return bad(format!("point {},{} outside screenshot", xy[0], xy[1]));
        }
        let Some(l) = label(group(pm.as_ref().unwrap(), 3)) else {
            return bad("point X Y takes an optional quoted label: point X Y \"label\"".into());
        };
        return Some(Parsed::Command(Command::new(
            "point_at",
            args! {"x" => xy[0], "y" => xy[1], "label" => l},
            raw,
            index,
        )));
    }

    if draw::is_draw_verb(&verb) {
        return draw::parse(&verb, &verb_word, &rest, raw, index, bounds, elements);
    }

    if STRING_VERBS.contains(&verb.as_str()) {
        let is_quoted = quoted(&rest);
        if !is_quoted && first_upper(&verb_word) {
            return None; // "Type the query into..." is prose, not a command
        }
        if let Some(t) = rest.strip_prefix(':') {
            rest = strip(t).to_string();
        }
        if unterminated_quote(&rest) {
            return bad("unterminated quoted string".into());
        }
        let t = unquote(&rest);
        if verb == "type" && t.is_empty() {
            return bad("type needs text".into());
        }
        if verb == "type" && len(&t) > MAX_TYPE_CHARS {
            return bad(format!("type text longer than {MAX_TYPE_CHARS} chars"));
        }
        if verb == "ask" && !(!strip(&t).is_empty() && len(&t) <= MAX_ASK_CHARS) {
            return bad(format!("ask needs one question (1-{MAX_ASK_CHARS} chars)"));
        }
        if verb == "point" && !(!strip(&t).is_empty() && len(&t) <= MAX_POINT_CHARS && is_printable(&t)) {
            return bad(format!(
                "point needs one short instruction (1-{MAX_POINT_CHARS} printable chars)"
            ));
        }
        if verb == "open" {
            if !(!strip(&t).is_empty() && len(&t) <= MAX_OPEN_CHARS && is_printable(&t)) {
                return bad(format!(
                    "open needs an app, folder or link (1-{MAX_OPEN_CHARS} printable chars)"
                ));
            }
            if let Some(error) = link_error(&t) {
                return bad(error.to_string());
            }
        }
        return Some(Parsed::Command(Command::new(&verb, args! {"text" => t}, raw, index)));
    }

    let tokens: Vec<&str> = r.sep.split(&rest).into_iter().filter(|t| !t.is_empty()).collect();
    let first_is_num = tokens.first().is_some_and(|t| starts_with_num(t));
    let cmd = |verb: &str, a: Map<String, Value>| Some(Parsed::Command(Command::new(verb, a, raw, index)));

    match verb.as_str() {
        "move" | "double" => {
            let Some(xy) = nums(&tokens, 2) else {
                return if first_is_num {
                    bad(format!("{verb} needs X Y"))
                } else {
                    None
                };
            };
            if !bounds.contains(xy[0], xy[1]) {
                return bad(format!("point {},{} outside screenshot", xy[0], xy[1]));
            }
            cmd(&verb, args! {"x" => xy[0], "y" => xy[1]})
        }
        "click" => {
            let Some(xy) = nums(&tokens, 2) else {
                return if first_is_num {
                    bad("click needs X Y".into())
                } else {
                    None
                };
            };
            if !bounds.contains(xy[0], xy[1]) {
                return bad(format!("point {},{} outside screenshot", xy[0], xy[1]));
            }
            let mut button = if verb_raw == "rightclick" || verb_raw == "right_click" {
                "right".to_string()
            } else {
                "left".to_string()
            };
            let mut count = 1;
            for t in &tokens[2..] {
                let tl = lower(t);
                if ["left", "right", "middle"].contains(&tl.as_str()) {
                    button = tl;
                } else if r.click_count.is_full(&tl) {
                    count = text::int(suffix(&tl, 1)).unwrap_or(0);
                } else {
                    return bad(format!("unknown click option {}", repr(t)));
                }
            }
            if !(1..=3).contains(&count) {
                return bad("click count must be 1-3".into());
            }
            cmd(
                "click",
                args! {"x" => xy[0], "y" => xy[1], "button" => button, "count" => count},
            )
        }
        "drag" => {
            let Some(v) = nums(&tokens, 4) else {
                return bad("drag needs X1 Y1 X2 Y2".into());
            };
            if !(bounds.contains(v[0], v[1]) && bounds.contains(v[2], v[3])) {
                return bad("drag point outside screenshot".into());
            }
            cmd("drag", args! {"x1" => v[0], "y1" => v[1], "x2" => v[2], "y2" => v[3]})
        }
        "scroll" => {
            let Some(v) = nums(&tokens, 4) else {
                return bad("scroll needs X Y DX DY".into());
            };
            if !bounds.contains(v[0], v[1]) {
                return bad("scroll point outside screenshot".into());
            }
            cmd("scroll", args! {"x" => v[0], "y" => v[1], "dx" => v[2], "dy" => v[3]})
        }
        "inspect" => {
            let Some(v) = nums(&tokens, 4) else {
                return bad("inspect needs X Y W H".into());
            };
            if v[2] <= 0 || v[3] <= 0 {
                return bad("inspect needs positive W H".into());
            }
            cmd("inspect", args! {"x" => v[0], "y" => v[1], "w" => v[2], "h" => v[3]})
        }
        "copy" => {
            let Some(v) = nums(&tokens, 4) else {
                return bad("copy needs X Y W H".into());
            };
            if v[2] < MIN_COPY_PX || v[3] < MIN_COPY_PX {
                return bad(format!("copy needs W and H of at least {MIN_COPY_PX}"));
            }
            if !bounds.contains(v[0], v[1]) {
                return bad("copy region starts outside screenshot".into());
            }
            cmd("copy", args! {"x" => v[0], "y" => v[1], "w" => v[2], "h" => v[3]})
        }
        "press" => {
            if tokens.is_empty() {
                return bad("press needs KEY[+KEY]".into());
            }
            let combo = if rest.contains('+') {
                parse_combo(&rest.replace(' ', ""), windows_keys)
            } else {
                parse_combo(tokens[0], windows_keys)
            };
            match combo {
                Some(keys) => cmd("press", args! {"keys" => keys}),
                None => bad(format!("unknown key in {}", repr(&rest))),
            }
        }
        "hold" | "release" => {
            if tokens.is_empty() {
                return bad(format!("{verb} needs KEY"));
            }
            if lower(tokens[0]) == "mouse" {
                let button = tokens.get(1).map_or("left".to_string(), |b| lower(b));
                if !["left", "right", "middle"].contains(&button.as_str()) {
                    return bad(format!("unknown mouse button {}", repr(tokens[1])));
                }
                return cmd(&verb, args! {"key" => "mouse", "button" => button, "modifier" => false});
            }
            match normalize_key(tokens[0], windows_keys) {
                Some(key) => {
                    let m = is_modifier(&key);
                    cmd(&verb, args! {"key" => key, "modifier" => m})
                }
                None if verb == "release" && lower(tokens[0]) == "all" => cmd("release", args! {"key" => "all"}),
                None => bad(format!("unknown key {}", repr(tokens[0]))),
            }
        }
        "wait" => {
            let Some(v) = nums(&tokens, 1) else {
                return bad("wait needs MS".into());
            };
            if !(0..=MAX_WAIT_MS).contains(&v[0]) {
                return bad(format!("wait must be 0-{MAX_WAIT_MS} ms"));
            }
            cmd("wait", args! {"ms" => v[0]})
        }
        "task" => {
            let (sub, tail) = rest.split_once(' ').unwrap_or((rest.as_str(), ""));
            let sub = lower(sub);
            if sub == "add" {
                if unterminated_quote(tail) {
                    return bad("unterminated quoted string".into());
                }
                let t = unquote(tail);
                if t.is_empty() {
                    return bad("task add needs text".into());
                }
                return cmd("task", args! {"op" => "add", "text" => t});
            }
            if sub == "activate" || sub == "done" {
                let tid = strip(tail).trim_matches('"');
                if !r.task_id.is_full(tid) {
                    return bad(format!("task {sub} needs a numeric ID"));
                }
                return cmd("task", args! {"op" => sub, "id" => text::int(tid)?});
            }
            bad("task needs add|activate|done".into())
        }
        _ => None,
    }
}

// ------------------------------------------------------------------ coordinates

pub const PIXELS: &str = "pixels";
pub const NORM1000: &str = "norm1000";

/// 0-1000 grid -> [0, size - 1] pixels (same rule as Gemini computer use).
pub fn grid_to_px(value: i64, size: i64) -> i64 {
    let v = value.clamp(0, GRID - 1);
    ((v as f64 / GRID as f64 * size as f64) as i64).min(size - 1).max(0)
}

/// A width or height on the grid -> pixels, at least 1.
pub fn grid_len_to_px(value: i64, size: i64) -> i64 {
    round(value.clamp(0, GRID) as f64 / GRID as f64 * size as f64).max(1)
}

/// Canonical line for a pointer command (used after a coordinate change).
pub fn format_command(cmd: &Command) -> String {
    if draw::is_any_draw_verb(&cmd.verb) {
        return draw::format_line(cmd);
    }
    let a = |k: &str| cmd.int(k);
    match cmd.verb.as_str() {
        "move" | "double" => format!("{} {} {}", cmd.verb, a("x"), a("y")),
        "click" => {
            let button = cmd.args.get("button").and_then(Value::as_str).unwrap_or("");
            let count = a("count");
            let tail = format!(" {button}") + &if count > 1 { format!(" x{count}") } else { String::new() };
            format!("click {} {}{tail}", a("x"), a("y"))
        }
        "drag" => format!("drag {} {} {} {}", a("x1"), a("y1"), a("x2"), a("y2")),
        "scroll" => format!("scroll {} {} {} {}", a("x"), a("y"), a("dx"), a("dy")),
        v if RECT_VERBS.contains(&v) => format!("{v} {} {} {} {}", a("x"), a("y"), a("w"), a("h")),
        "point_at" => {
            let l = cmd.args.get("label").and_then(Value::as_str).unwrap_or("");
            format!("point {} {}", a("x"), a("y"))
                + &if l.is_empty() {
                    String::new()
                } else {
                    format!(" {}", quote(l))
                }
        }
        _ => cmd.raw.clone(),
    }
}

/// A command written on the 0-1000 grid, in frame pixels.
pub fn grid_to_frame(cmd: Command, width: i64, height: i64) -> Parsed {
    if draw::is_any_draw_verb(&cmd.verb) {
        return draw::to_frame(cmd, width, height);
    }
    if !is_coord_verb(&cmd.verb) {
        return Parsed::Command(cmd);
    }
    let mut a = cmd.args.clone();
    for (kx, ky) in [("x", "y"), ("x1", "y1"), ("x2", "y2")] {
        if let (Some(x), Some(y)) = (a.get(kx).and_then(Value::as_i64), a.get(ky).and_then(Value::as_i64)) {
            a.insert(kx.into(), json!(grid_to_px(x, width)));
            a.insert(ky.into(), json!(grid_to_px(y, height)));
        }
    }
    if RECT_VERBS.contains(&cmd.verb.as_str()) {
        let w = a.get("w").and_then(Value::as_i64).unwrap_or(0);
        let h = a.get("h").and_then(Value::as_i64).unwrap_or(0);
        a.insert("w".into(), json!(grid_len_to_px(w, width)));
        a.insert("h".into(), json!(grid_len_to_px(h, height)));
    }
    let mut out = Command::new(&cmd.verb, a, &cmd.raw, cmd.index);
    out.source = Some(cmd.raw.clone());
    out.raw = format_command(&out);
    Parsed::Command(out)
}

/// Feed streamed text; get complete, validated commands back immediately.
#[derive(Debug, Clone)]
pub struct LineParser {
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub buffer: String,
    pub count: i64,
    pub in_fence: bool,
    pub prose: Vec<String>,
    pub space: String,
    pub elements: Option<Elements>,
    pub windows_keys: bool,
    /// An open `<invoke>` block. Sonnet 5.5 sometimes writes a tool call as
    /// text; the block becomes one command line (TICKETS.md #19).
    pub invoke: Option<Invoke>,
    /// The verb of the last block that could not be read as a command (no
    /// arguments): the planner's feedback names it.
    pub unread_invoke: String,
    /// Blocks closed so far, and those of them nothing could be read from.
    /// An empty block is often followed by the command itself on a plain
    /// line, so reading goes on after one; a block that gave a command is
    /// often followed by the same command again, so nothing after it counts
    /// (TICKETS.md #21).
    pub invokes: u32,
    pub unread_invokes: u32,
    pub over: bool,
}

/// One reply was 1,231 tokens of empty blocks: this many end it.
const MAX_UNREAD_INVOKES: u32 = 3;

/// A tool call written as text: its name, its parameters, and the command
/// lines written inside it.
#[derive(Debug, Clone, Default)]
pub struct Invoke {
    pub name: String,
    pub params: Vec<(String, String)>,
    pub made: usize,
}

impl LineParser {
    pub fn new(
        width: Option<i64>,
        height: Option<i64>,
        space: &str,
        elements: Option<Elements>,
        windows_keys: bool,
    ) -> Result<LineParser, String> {
        if space != PIXELS && space != NORM1000 {
            return Err(format!(
                "unknown coordinate space {}; use one of ('pixels', 'norm1000')",
                repr(space)
            ));
        }
        if space == NORM1000 && !matches!((width, height), (Some(w), Some(h)) if w > 0 && h > 0) {
            let show = |v: Option<i64>| v.map_or("None".to_string(), |v| v.to_string());
            return Err(format!(
                "norm1000 needs the frame width and height, got {}x{}",
                show(width),
                show(height)
            ));
        }
        Ok(LineParser {
            width,
            height,
            buffer: String::new(),
            count: 0,
            in_fence: false,
            prose: vec![],
            space: space.into(),
            elements,
            windows_keys,
            invoke: None,
            unread_invoke: String::new(),
            invokes: 0,
            unread_invokes: 0,
            over: false,
        })
    }

    pub fn feed(&mut self, chunk: &str) -> Vec<Parsed> {
        self.buffer.push_str(chunk);
        let mut out = vec![];
        while !self.over
            && let Some(i) = self.buffer.find('\n')
        {
            let line = self.buffer[..i].to_string();
            self.buffer = self.buffer[i + 1..].to_string();
            out.extend(self.line(&line));
        }
        out
    }

    pub fn flush(&mut self) -> Vec<Parsed> {
        let line = std::mem::take(&mut self.buffer);
        if self.over {
            return vec![];
        }
        let mut out = if strip(&line).is_empty() {
            vec![]
        } else {
            self.line(&line)
        };
        if self.invoke.is_some() {
            out.extend(self.close_invoke()); // the reply stopped at </invoke>
        }
        out
    }

    fn line(&mut self, line: &str) -> Vec<Parsed> {
        if !self.in_fence && has_invoke_tag(line) {
            let mut out = vec![];
            for piece in invoke_pieces(line) {
                if self.over {
                    break;
                }
                out.extend(self.invoke_piece(&piece));
            }
            return out;
        }
        let out = self.plain(line);
        if let Some(inv) = self.invoke.as_mut() {
            inv.made += out.len(); // a command line written inside the block
        }
        out
    }

    fn invoke_piece(&mut self, piece: &str) -> Vec<Parsed> {
        let s = strip(piece).to_string();
        if s.starts_with("<invoke") {
            let mut out = if self.invoke.is_some() {
                self.close_invoke()
            } else {
                vec![]
            };
            if self.over {
                return out;
            }
            let (head, rest) = s.split_once('>').unwrap_or((&s, ""));
            self.invoke = Some(Invoke {
                name: attr_name(head).unwrap_or_default(),
                ..Invoke::default()
            });
            self.prose.push(format!("{head}>"));
            if !strip(rest).is_empty() {
                out.extend(self.line(rest)); // <invoke>press #8
            }
            return out;
        }
        if s.starts_with("</invoke") {
            let (head, rest) = s.split_once('>').unwrap_or((&s, ""));
            self.prose.push(format!("{head}>"));
            let mut out = if self.invoke.is_some() {
                self.close_invoke()
            } else {
                vec![]
            };
            if !strip(rest).is_empty() && !self.over {
                out.extend(self.line(rest));
            }
            return out;
        }
        if let Some((name, value)) = parameter(&s) {
            self.prose.push(s);
            // An open block, or one whose <invoke> line was lost.
            self.invoke
                .get_or_insert_with(Invoke::default)
                .params
                .push((name, value));
            return vec![];
        }
        if ["</parameter", "<function_calls", "</function_calls"]
            .iter()
            .any(|t| s.starts_with(t))
        {
            return vec![];
        }
        if s.is_empty() { vec![] } else { self.line(piece) }
    }

    fn close_invoke(&mut self) -> Vec<Parsed> {
        let Some(inv) = self.invoke.take() else { return vec![] };
        self.invokes += 1;
        self.over = true;
        if inv.made > 0 {
            return vec![]; // it held plain command lines, already run
        }
        // With nothing in it, `<invoke name="note">` is no command either: the
        // line it means comes after it.
        let lines = if inv.params.is_empty() {
            vec![]
        } else {
            invoke_lines(&inv.name, &inv.params)
        };
        for line in lines {
            if let Some(Parsed::Command(c)) = self.parse(&line) {
                self.count += 1;
                return vec![Parsed::Command(c)];
            }
        }
        self.unread_invoke = invoke_verb(&inv.name, &inv.params);
        self.unread_invokes += 1;
        self.over = self.unread_invokes >= MAX_UNREAD_INVOKES;
        vec![]
    }

    fn plain(&mut self, line: &str) -> Vec<Parsed> {
        let stripped = strip(line).to_string();
        let mut line = line.to_string();
        if stripped.starts_with("```") {
            self.in_fence = !self.in_fence;
            let rest = strip(stripped.trim_start_matches('`')).to_string();
            // ```text -> language tag, ignore; ```click 1 2``` -> command
            if rest.is_empty() || res().fence_tag.is_full(&rest) && !is_verb(&lower(&rest)) {
                return vec![];
            }
            line = rest;
        }
        match self.parse(&line) {
            None => {
                if !stripped.is_empty() {
                    self.prose.push(stripped);
                }
                vec![]
            }
            Some(p) => {
                self.count += 1;
                vec![p]
            }
        }
    }

    fn parse(&self, line: &str) -> Option<Parsed> {
        if self.space == NORM1000 {
            let p = parse_line(
                line,
                Some(GRID + 1),
                Some(GRID + 1),
                self.count,
                self.elements.as_ref(),
                self.windows_keys,
            );
            match p {
                Some(Parsed::Command(c)) => Some(grid_to_frame(c, self.width.unwrap(), self.height.unwrap())),
                other => other,
            }
        } else {
            parse_line(
                line,
                self.width,
                self.height,
                self.count,
                self.elements.as_ref(),
                self.windows_keys,
            )
        }
    }
}

/// `INVOKE_TAG`: `<invoke`, `</invoke` or `<parameter`, each as a whole word.
fn tag_at(s: &str, i: usize) -> bool {
    let rest = &s[i..];
    ["<invoke", "</invoke", "<parameter"].iter().any(|t| {
        rest.starts_with(t)
            && !rest[t.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

fn has_invoke_tag(s: &str) -> bool {
    s.match_indices('<').any(|(i, _)| tag_at(s, i))
}

/// `INVOKE_PIECES`: text before the first `<`, then each tag with the text up
/// to the next tag.
fn invoke_pieces(s: &str) -> Vec<String> {
    let first = s.find('<');
    let mut cuts: Vec<usize> = s
        .match_indices('<')
        .map(|(i, _)| i)
        .filter(|&i| Some(i) == first || tag_at(s, i))
        .collect();
    if cuts.first() != Some(&0) {
        cuts.insert(0, 0);
    }
    cuts.push(s.len());
    cuts.windows(2)
        .map(|w| s[w[0]..w[1]].to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// The value of `name="..."` in a tag.
fn attr_name(tag: &str) -> Option<String> {
    let mut rest = tag;
    while let Some(i) = rest.find("name") {
        let after = rest[i + 4..].trim_start();
        if let Some(after) = after.strip_prefix('=') {
            if let Some(v) = after.trim_start().strip_prefix('"') {
                return v.find('"').map(|j| v[..j].to_string());
            }
        }
        rest = &rest[i + 4..];
    }
    None
}

/// `<parameter name="x">value</parameter>`: (name, value).
fn parameter(s: &str) -> Option<(String, String)> {
    if !s.starts_with("<parameter") || !tag_at(s, 0) {
        return None;
    }
    let i = s.find("name")?;
    let after = s[i + 4..]
        .trim_start()
        .strip_prefix('=')?
        .trim_start()
        .strip_prefix('"')?;
    let j = after.find('"')?;
    let name = after[..j].to_string();
    let value = after[j + 1..].trim_start().strip_prefix('>')?;
    let value = value.strip_suffix("</parameter>").unwrap_or(value);
    Some((name, value.to_string()))
}

fn verb_of(word: &str) -> String {
    let w = lower(strip(word));
    VERB_ALIASES
        .iter()
        .find(|(a, _)| *a == w)
        .map_or(w.clone(), |(_, b)| b.to_string())
}

fn command_verb(v: &str) -> bool {
    VERBS.contains(&verb_of(v).as_str())
}

const NAME_PARAMS: &[&str] = &["name", "tool", "command", "action"];
const ELEMENT_PARAMS: &[&str] = &["id", "element", "element_id", "target", "index", "ref", "number"];
const ELEMENT_ID_VERBS: &[&str] = &["press", "click", "focus", "type", "double"];

fn name_param(k: &str) -> bool {
    NAME_PARAMS.contains(&lower(strip(k)).as_str())
}

/// `invoke_verb`: the verb a text tool call names: its name, a parameter
/// named like a verb, or the value of a `name` parameter.
pub fn invoke_verb(name: &str, params: &[(String, String)]) -> String {
    if command_verb(name) {
        return verb_of(name);
    }
    if let Some((k, _)) = params.iter().find(|(k, _)| command_verb(k)) {
        return verb_of(k);
    }
    params
        .iter()
        .find(|(k, v)| name_param(k) && command_verb(v))
        .map_or(String::new(), |(_, v)| verb_of(v))
}

/// `invoke_lines`: the command lines a tool call written as text may mean,
/// best first. `<invoke name="press"><parameter name="target">#8</parameter>`
/// is `press #8`; a parameter named like a verb names it. Values that are not
/// one word, number or #id are quoted in the first try.
pub fn invoke_lines(name: &str, params: &[(String, String)]) -> Vec<String> {
    let mut name = name.to_string();
    let mut params = params.to_vec();
    if !command_verb(&name) {
        // <invoke><parameter name="name">press</parameter><parameter name="key">enter</parameter>
        if let Some(i) = params.iter().position(|(k, v)| name_param(k) && command_verb(v)) {
            name = params.remove(i).1;
        }
    }
    let params = &params[..];
    let mut verb = lower(strip(&name));
    // An element id given as a bare number (<parameter name="id">8</parameter>) is #8, not the key 8.
    let element_verb = ELEMENT_ID_VERBS.contains(&verb_of(&verb).as_str());
    let mut vals: Vec<String> = params
        .iter()
        .map(|(k, v)| {
            let v = strip(v);
            let id = !v.is_empty() && v.chars().all(|c| c.is_ascii_digit());
            if element_verb && id && ELEMENT_PARAMS.contains(&lower(strip(k)).as_str()) {
                format!("#{v}")
            } else {
                v.to_string()
            }
        })
        .filter(|v| !v.is_empty())
        .collect();
    if !command_verb(&verb) {
        let Some(named) = params.iter().find(|(k, _)| command_verb(&lower(strip(k)))) else {
            return vec![];
        };
        verb = lower(strip(&named.0));
        vals = params
            .iter()
            .filter(|p| *p != named && !strip(&p.1).is_empty())
            .map(|(_, v)| strip(v).to_string())
            .collect();
        vals.insert(0, strip(&named.1).to_string());
    }
    let word = |v: &str| {
        let n = v.strip_prefix('#').unwrap_or(v);
        let n = n.strip_prefix('-').unwrap_or(n);
        (!n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            || (!v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || "+_.-".contains(c)))
    };
    let q = |v: &String| {
        if word(v) || (v.chars().count() >= 2 && v.starts_with('"') && v.ends_with('"')) {
            v.clone()
        } else {
            quote(v)
        }
    };
    let join = |vs: Vec<String>| strip(&[vec![verb.clone()], vs].concat().join(" ")).to_string();
    let plain = join(vals.clone());
    let quoted = join(vals.iter().map(q).collect());
    if quoted == plain {
        vec![plain]
    } else {
        vec![quoted, plain]
    }
}

#[cfg(test)]
mod invoke_tests {
    use super::*;

    fn run(text: &str) -> Vec<String> {
        let mut p = LineParser::new(Some(576), Some(1280), PIXELS, None, false).unwrap();
        let mut out = p.feed(text);
        out.extend(p.flush());
        out.into_iter()
            .map(|p| match p {
                Parsed::Command(c) => c.raw,
                Parsed::Rejected(r) => format!("rejected {}", r.raw),
            })
            .collect()
    }

    #[test]
    fn a_text_tool_call_reads_as_the_command_line_it_spells() {
        assert_eq!(
            run(
                "Tap it.\n<invoke name=\"click\">\n<parameter name=\"x\">288</parameter>\n<parameter name=\"y\">1192</parameter>\n"
            ),
            ["click 288 1192"]
        );
        assert_eq!(
            run("<invoke name=\"ask\">\n<parameter name=\"question\">Turn off auto-rotate?</parameter>\n"),
            ["ask \"Turn off auto-rotate?\""]
        );
        assert_eq!(
            run("<invoke name=\"open\"><parameter name=\"app\">Google Play Store</parameter></invoke>"),
            ["open \"Google Play Store\""]
        );
        assert_eq!(
            run("<parameter name=\"press\">enter</parameter>\n</invoke>"),
            ["press enter"]
        );
        assert_eq!(run("<invoke>\npress enter\n</invoke>\n"), ["press enter"]);
        assert!(run("<invoke name=\"scroll\">\n</invoke>").is_empty());
    }

    /// The command itself after an empty block, the same command again after
    /// a full one (TICKETS.md #21; tests/test_commands.py has the same cases).
    #[test]
    fn the_command_after_a_text_tool_call() {
        assert_eq!(
            run("Look again.\n\n<invoke name=\"wait\">\n</invoke>\n\nwait 1500"),
            ["wait 1500"]
        );
        assert_eq!(
            run("<invoke name=\"note\">\n</invoke>\nnote \"Plan\"\npress enter\n"),
            ["note \"Plan\"", "press enter"]
        );
        for text in [
            "<invoke name=\"press\">\n<parameter name=\"key\">enter</parameter>\n</invoke>\n\npress enter\n</parameter>\n</invoke>",
            "<invoke>\npress enter\n</invoke>\nscroll 288 900 0 600\n",
            "<invoke name=\"press\"><parameter name=\"key\">enter</parameter></invoke><invoke name=\"wait\"><parameter name=\"ms\">900</parameter></invoke>",
        ] {
            assert_eq!(run(text), ["press enter"], "{text}");
        }
        let junk = "<invoke name=\"scroll\">\n</invoke>\n".repeat(40) + "press enter\n";
        assert!(run(&junk).is_empty());
    }

    #[test]
    fn more_shapes_of_text_tool_calls() {
        assert_eq!(run("<invoke>click 288 1192"), ["click 288 1192"]);
        assert_eq!(
            run("<invoke>\n<parameter name=\"name\">press</parameter>\n<parameter name=\"key\">enter</parameter>\n"),
            ["press enter"]
        );
        let mut p = LineParser::new(Some(576), Some(1280), PIXELS, None, false).unwrap();
        p.feed("I'll open it.\n<invoke name=\"press\">\n");
        assert!(p.flush().is_empty());
        assert_eq!(p.unread_invoke, "press");
        assert_eq!(invoke_lines("press", &[("id".into(), "8".into())]), ["press #8"]);
        assert_eq!(invoke_lines("wait", &[("id".into(), "8".into())]), ["wait 8"]);
    }
}
