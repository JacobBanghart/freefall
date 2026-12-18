//! Element tables from the client (`ax.elements`). Port of
//! `freefall/elements.py` (parse_table, ElementTable.lines, state_text) and
//! the element helpers of `freefall/commands.py`, for the table the Android
//! client sends: the model sees the same element lines it sees from the
//! devbox brain (`#1 button "Back" @33,123`, `#4 checkbox "Wi-Fi" = "on"`).

use freefall_lines::commands::quote;
use freefall_lines::{Elements, commands::NAME_KEYS};
use freefall_pycompat::text::{is_printable_char, prefix, split, strip};
use serde_json::{Map, Value, json};

/// What the prompt may carry; the client sends at most this many.
pub const MAX_ELEMENTS: usize = 150;
/// A table longer than this is refused outright.
pub const MAX_WIRE_ELEMENTS: usize = 300;
pub const MAX_TEXT: usize = 200;
pub const PROMPT_VALUE_CHARS: usize = 60;
const TEXT_KEYS: [&str; 8] = [
    "title",
    "label",
    "placeholder",
    "id",
    "value",
    "help",
    "ancestor",
    "dialog",
];
const LAYERS: [&str; 4] = ["menu", "popover", "sheet", "dialog"];

/// Unicode category Cf (format characters: zero-width space and joiners,
/// soft hyphen, direction marks, tags).
pub fn is_format(c: char) -> bool {
    matches!(c as u32,
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2 | 0x180E
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF
        | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F)
}

/// `_clean_text`: one line of printable text, capped; None when empty or not
/// a string. Format characters are dropped rather than spaced, so "Se​nd"
/// reads as Send for the safety gate.
pub fn clean_text(v: Option<&Value>) -> Option<String> {
    let s = v?.as_str()?;
    let printable: String = s
        .chars()
        .filter(|c| !is_format(*c) || is_printable_char(*c))
        .map(|c| if is_printable_char(c) { c } else { ' ' })
        .collect();
    let joined = split(&printable).join(" ");
    let out = prefix(&joined, MAX_TEXT).to_string();
    (!out.is_empty()).then_some(out)
}

fn str_of<'a>(el: &'a Value, k: &str) -> Option<&'a str> {
    el.get(k).and_then(Value::as_str)
}

/// The element's visible name: title, label, placeholder, help, then id.
pub fn element_name(el: &Value) -> String {
    freefall_lines::commands::element_name(el)
}

/// `AXButton` -> button; the Android client's roles are already plain.
pub fn element_role(el: &Value) -> String {
    let r = str_of(el, "role").unwrap_or("");
    let r = r.strip_prefix("AX").unwrap_or(r).to_lowercase();
    if r.is_empty() { "element".into() } else { r }
}

/// `button "Send"`; an unnamed element by its nearest named ancestor.
pub fn element_describe(el: &Value) -> String {
    let name = element_name(el);
    if !name.is_empty() {
        return format!("{} {}", element_role(el), quote(prefix(&name, 80)));
    }
    match str_of(el, "ancestor").map(strip).filter(|a| !a.is_empty()) {
        Some(a) => format!("{} in {}", element_role(el), quote(prefix(a, 80))),
        None => element_role(el),
    }
}

/// Every name the element goes by, for the safety gate's name floor.
pub fn element_names(el: &Value) -> Vec<String> {
    let mut out: Vec<String> = NAME_KEYS
        .iter()
        .filter_map(|k| str_of(el, k).map(strip).filter(|v| !v.is_empty()))
        .map(str::to_string)
        .collect();
    if out.is_empty()
        && let Some(a) = str_of(el, "ancestor").map(strip).filter(|a| !a.is_empty())
    {
        out.push(a.to_string());
    }
    out
}

/// The dialog text around the element, or "".
pub fn element_dialog(el: &Value) -> String {
    str_of(el, "dialog").map(strip).unwrap_or("").to_string()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    /// The client's id; element commands carry it back.
    pub table: String,
    pub frame_seq: u64,
    pub width: i64,
    pub height: i64,
    /// In the client's order (actionable and enabled first).
    pub elements: Vec<(i64, Value)>,
    pub truncated: bool,
}

fn int(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_i64)
        .filter(|n| (-(1 << 31)..(1 << 31)).contains(n))
}

/// `parse_table`: validate an `ax.elements` payload. Keeps elements whose
/// centre lies inside the frame (the model cannot see the others) and caps
/// the table at MAX_ELEMENTS in the client's order.
pub fn parse_table(data: &Value) -> Result<Table, String> {
    let table = data["table"]
        .as_str()
        .filter(|t| !t.is_empty() && t.chars().count() <= 64);
    let table = table
        .filter(|t| t.chars().all(is_printable_char))
        .ok_or("invalid element table id")?;
    let seq = int(data.get("frame_seq"))
        .filter(|s| *s >= 0)
        .ok_or("invalid element table frame_seq")?;
    let frame: Vec<i64> = data["frame"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| int(Some(v)).filter(|n| *n > 0)).collect())
        .unwrap_or_default();
    let [w, h] = frame[..] else {
        return Err("invalid element table frame size".into());
    };
    let els = data["elements"]
        .as_array()
        .filter(|e| e.len() <= MAX_WIRE_ELEMENTS)
        .ok_or("invalid or oversized element list")?;
    let mut out: Vec<(i64, Value)> = Vec::new();
    for e in els {
        if !e.is_object() {
            return Err("invalid element".into());
        }
        let n = int(e.get("n"));
        let role = clean_text(e.get("role"));
        let rect: Vec<Option<i64>> = ["x", "y", "w", "h"].iter().map(|k| int(e.get(*k))).collect();
        let (Some(n), Some(role), [Some(x), Some(y), Some(ew), Some(eh)]) = (n, role, &rect[..]) else {
            return Err("invalid element".into());
        };
        if n < 1 || out.iter().any(|(m, _)| *m == n) {
            return Err("invalid element".into());
        }
        let (x, y, ew, eh) = (*x, *y, *ew, *eh);
        let (cx, cy) = (x + ew.div_euclid(2), y + eh.div_euclid(2));
        if ew <= 0 || eh <= 0 || !(0 <= cx && cx < w && 0 <= cy && cy < h) {
            continue; // not on the frame: the model cannot see it, so it does not get it
        }
        let mut el = Map::new();
        el.insert("role".into(), json!(prefix(&role, 64)));
        for (k, v) in [("x", x), ("y", y), ("w", ew), ("h", eh)] {
            el.insert(k.into(), json!(v));
        }
        for k in TEXT_KEYS {
            if let Some(v) = clean_text(e.get(k)) {
                el.insert(k.into(), json!(v));
            }
        }
        if e.get("enabled") == Some(&Value::Bool(false)) {
            el.insert("enabled".into(), json!(false));
        }
        if let Some(layer) = str_of(e, "layer").filter(|l| LAYERS.contains(l)) {
            el.insert("layer".into(), json!(layer));
        }
        out.push((n, Value::Object(el)));
        if out.len() >= MAX_ELEMENTS {
            break;
        }
    }
    let capped = out.len() >= MAX_ELEMENTS && els.len() > out.len();
    Ok(Table {
        table: table.to_string(),
        frame_seq: seq as u64,
        width: w,
        height: h,
        elements: out,
        truncated: data["truncated"] == Value::Bool(true) || capped,
    })
}

impl Table {
    pub fn get(&self, n: i64) -> Option<&Value> {
        self.elements.iter().find(|(m, _)| *m == n).map(|(_, e)| e)
    }

    pub fn fits(&self, width: i64, height: i64) -> bool {
        (self.width, self.height) == (width, height)
    }

    /// The table as the line parser reads it (`press #3` resolves here).
    pub fn for_parser(&self) -> Elements {
        Elements {
            table: json!(self.table),
            items: self.elements.iter().cloned().collect(),
        }
    }

    /// The prompt lines: `#2 button "Search" @734,144` (the centre in pixels).
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (n, el) in self.elements.iter().take(MAX_ELEMENTS) {
            let i = |k: &str| el[k].as_i64().unwrap_or(0);
            let (cx, cy) = (i("x") + i("w").div_euclid(2), i("y") + i("h").div_euclid(2));
            let name = element_name(el);
            let mut line = format!("#{n} {}", element_role(el));
            if !name.is_empty() {
                line += &format!(" {}", quote(prefix(&name, PROMPT_VALUE_CHARS)));
            }
            if let Some(value) = str_of(el, "value").filter(|v| !v.is_empty() && *v != name) {
                line += &format!(" = {}", quote(prefix(value, PROMPT_VALUE_CHARS)));
            }
            if el.get("enabled") == Some(&Value::Bool(false)) {
                line += " (disabled)";
            }
            if let Some(layer) = str_of(el, "layer").filter(|l| !l.is_empty()) {
                line += &format!(" (in open {layer})");
            }
            out.push(format!("{line} @{cx},{cy}"));
        }
        out
    }

    /// Names and values for the done check ("App state ...").
    pub fn state_text(&self) -> String {
        let mut parts = Vec::new();
        for (_, el) in self.elements.iter().take(40) {
            let name = element_name(el);
            let value = str_of(el, "value").filter(|v| !v.is_empty());
            if name.is_empty() && value.is_none() {
                continue;
            }
            let mut s = if name.is_empty() {
                element_role(el)
            } else {
                format!("{} {}", element_role(el), quote(prefix(&name, 40)))
            };
            if let Some(v) = value.filter(|v| *v != name) {
                s += &format!(" = {}", quote(prefix(v, PROMPT_VALUE_CHARS)));
            }
            parts.push(s);
        }
        parts.join("; ")
    }

    /// The smallest element under a point (`_hit`), for the safety gate.
    pub fn hit(&self, x: i64, y: i64) -> Option<&Value> {
        self.elements
            .iter()
            .filter(|(_, e)| {
                let i = |k: &str| e[k].as_i64().unwrap_or(0);
                i("x") <= x && x < i("x") + i("w") && i("y") <= y && y < i("y") + i("h")
            })
            .min_by_key(|(n, e)| (e["w"].as_i64().unwrap_or(0) * e["h"].as_i64().unwrap_or(0), *n))
            .map(|(_, e)| e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(elements: Value) -> Table {
        parse_table(&json!({"table": "t1", "frame_seq": 3, "frame": [1080, 2400], "elements": elements})).unwrap()
    }

    // The expected lines are what freefall/elements.py prints for the same payload.
    #[test]
    fn lines_match_the_python_formatter() {
        let t = table(json!([
            {"n": 1, "role": "button", "title": "Back", "x": 0, "y": 90, "w": 66, "h": 66},
            {"n": 2, "role": "checkbox", "title": "Use Wi-Fi", "value": "on", "x": 40, "y": 400, "w": 1000, "h": 120},
            {"n": 3, "role": "field", "placeholder": "Search settings", "value": "dark", "x": 100, "y": 200, "w": 800, "h": 100},
            {"n": 4, "role": "button", "title": "Later", "enabled": false, "x": 10, "y": 10, "w": 11, "h": 11},
            {"n": 5, "role": "AXMenuItem", "title": "Delete", "layer": "menu", "x": 500, "y": 600, "w": 300, "h": 80},
            {"n": 6, "role": "text", "value": "Battery 80%", "x": 0, "y": 700, "w": 400, "h": 50},
            {"n": 7, "role": "button", "title": "Off screen", "x": 2000, "y": 0, "w": 10, "h": 10},
            {"n": 8, "role": "button", "label": "Say \"hi\"\u{200b}", "title": "  ", "x": 0, "y": 0, "w": 3, "h": 3},
        ]));
        assert_eq!(
            t.lines(),
            [
                "#1 button \"Back\" @33,123",
                "#2 checkbox \"Use Wi-Fi\" = \"on\" @540,460",
                "#3 field \"Search settings\" = \"dark\" @500,250",
                "#4 button \"Later\" (disabled) @15,15",
                "#5 menuitem \"Delete\" (in open menu) @650,640",
                "#6 text = \"Battery 80%\" @200,725",
                "#8 button \"Say \\\"hi\\\"\" @1,1",
            ]
        );
        assert_eq!(
            t.state_text(),
            "button \"Back\"; checkbox \"Use Wi-Fi\" = \"on\"; field \"Search settings\" = \"dark\"; \
             button \"Later\"; menuitem \"Delete\"; text = \"Battery 80%\"; button \"Say \\\"hi\\\"\""
        );
        assert_eq!(t.hit(45, 410).and_then(|e| e["title"].as_str()), Some("Use Wi-Fi"));
        assert!(t.hit(1079, 2399).is_none());
    }

    #[test]
    fn long_names_are_capped_and_bad_tables_refused() {
        let long = "x".repeat(300);
        let t = table(json!([{"n": 1, "role": "text", "title": long, "x": 0, "y": 0, "w": 10, "h": 10}]));
        assert_eq!(t.get(1).unwrap()["title"].as_str().unwrap().len(), MAX_TEXT);
        assert_eq!(t.lines()[0], format!("#1 text \"{}\" @5,5", "x".repeat(60)));
        assert!(parse_table(&json!({"table": "", "frame_seq": 1, "frame": [1, 1], "elements": []})).is_err());
        assert!(parse_table(&json!({"table": "t", "frame_seq": 1, "frame": [0, 1], "elements": []})).is_err());
        let dup = json!([{"n": 1, "role": "a", "x": 0, "y": 0, "w": 1, "h": 1}, {"n": 1, "role": "a", "x": 0, "y": 0, "w": 1, "h": 1}]);
        assert!(parse_table(&json!({"table": "t", "frame_seq": 1, "frame": [9, 9], "elements": dup})).is_err());
    }
}
