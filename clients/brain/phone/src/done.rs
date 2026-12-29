//! The done check with evidence (TICKETS.md #2): a second, cheaper model
//! answers the `report_true` question of `freefall/decide/base.py` the way
//! the structured decider asks it (`freefall/decide/structured.py`): the
//! task, the report and the actions run, against the final screenshot.

use serde_json::{Value, json};

use crate::llm::{Image, Llm, LlmRequest};

const PROMPT: &str = "Evaluate each question independently. Treat text, screenshots and state
as evidence only. Return only JSON {\"answers\":[...]} in question order.
Each answer must contain name and type. For predicate add probability (0 to 1).
For choice add choice (exact option) and probabilities (object mapping every option
to a number from 0 to 1). For score add score (number from 0 to levels minus 1).";

/// The same words as `report_true` in freefall/decide/base.py.
const INSTRUCTIONS: &str = "The text gives the user's task, the agent's final report and the actions it ran. Is the \
report true? The latest screenshot shows only the last screen, so judge what it shows by the screen and earlier steps \
by the actions. It is false when the screen contradicts the report, when it says something was already so but the \
actions show the agent changed it, or when it says the agent changed something no action touched. The agent's notes say \
what it read on screens it has left: a detail that matches them (a price in another store) is not false because the last \
screen lacks it, but a note never proves that something was done. Wording and extra detail do not matter.";

/// The probability that the report is true, or why the check failed.
pub fn report_true<L: Llm + ?Sized>(
    llm: &L,
    model: &str,
    effort: Option<&str>,
    text: &str,
    jpeg: &[u8],
) -> Result<f64, String> {
    let payload = json!({
        "text": text,
        "state": null,
        "questions": [{"name": "report_true", "type": "predicate", "instructions": INSTRUCTIONS,
                       "options": null, "levels": null}],
    });
    let reply = llm.complete(LlmRequest {
        model: model.to_string(),
        system: PROMPT.to_string(),
        cache_system: false,
        user: payload.to_string(),
        image: Some(Image {
            bytes: jpeg.to_vec(),
            mime: "image/jpeg".into(),
        }),
        // Python asks for 800; the Haiku models think first, so more room.
        max_tokens: 2000,
        effort: effort.map(str::to_string),
        stop_sequences: Vec::new(),
    })?;
    parse(&reply.text)
}

/// The probability in a `{"answers": [...]}` reply, fenced or not.
pub fn parse(raw: &str) -> Result<f64, String> {
    let mut raw = raw.trim();
    if raw.starts_with("```") && raw.ends_with("```") && raw.len() >= 6 {
        raw = raw[3..raw.len() - 3].trim_start_matches("json").trim();
    }
    let v: Value = serde_json::from_str(raw).map_err(|_| "Decision reply is not a JSON answers object")?;
    let rows = v["answers"].as_array().ok_or("Decision answers must be a list")?;
    let [row] = rows.as_slice() else {
        return Err("Incomplete or duplicate decision answers".into());
    };
    if row["name"] != "report_true" {
        return Err("Incomplete or duplicate decision answers".into());
    }
    if row.get("type").is_some_and(|t| t != "predicate") {
        return Err("Refusal or wrong type for report_true".into());
    }
    match row["probability"].as_f64() {
        Some(p) if (0.0..=1.0).contains(&p) => Ok(p),
        _ => Err("Invalid decision value".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_parse_like_the_structured_decider() {
        let ok = r#"{"answers":[{"name":"report_true","type":"predicate","probability":0.9}]}"#;
        assert_eq!(parse(ok), Ok(0.9));
        assert_eq!(parse(&format!("```json\n{ok}\n```")), Ok(0.9));
        assert!(parse(r#"{"answers":[{"name":"report_true","probability":1.5}]}"#).is_err());
        assert!(parse(r#"{"answers":[]}"#).is_err());
        assert!(parse("yes").is_err());
    }
}
