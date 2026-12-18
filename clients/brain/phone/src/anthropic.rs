//! The Anthropic Messages API as bytes in and bytes out: the request body and
//! headers for an [`LlmRequest`], and the [`LlmReply`] in a response. The app
//! sends them with its own HTTP client. Non-streaming: the phone brain parses
//! the whole reply once it is in (the devbox brain streams and runs lines as
//! they arrive; see `freefall/providers/anthropic.py`, which this follows).

use serde_json::{Value, json};

use crate::llm::{LlmReply, LlmRequest, Usage};

pub const URL: &str = "https://api.anthropic.com/v1/messages";
pub const API_VERSION: &str = "2023-06-01";

/// The request headers. The key goes in `x-api-key` and nowhere else.
pub fn headers(key: &str) -> [(&'static str, String); 3] {
    [
        ("x-api-key", key.to_string()),
        ("anthropic-version", API_VERSION.to_string()),
        ("content-type", "application/json".to_string()),
    ]
}

/// The JSON body for `req`.
pub fn body(req: &LlmRequest) -> Vec<u8> {
    let mut content = Vec::new();
    if let Some(image) = &req.image {
        content.push(json!({
            "type": "image",
            "source": {"type": "base64", "media_type": image.mime, "data": base64(&image.bytes)},
        }));
    }
    content.push(json!({"type": "text", "text": req.user}));
    let mut system = json!({"type": "text", "text": req.system});
    if req.cache_system {
        system["cache_control"] = json!({"type": "ephemeral"});
    }
    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_tokens,
        "system": [system],
        "messages": [{"role": "user", "content": content}],
    });
    if !req.stop_sequences.is_empty() {
        body["stop_sequences"] = json!(req.stop_sequences);
    }
    if let Some(effort) = req.effort.as_deref().filter(|e| !e.is_empty()) {
        body["output_config"] = json!({"effort": effort});
    }
    body.to_string().into_bytes()
}

/// The reply in a response with this status and body. An API error, a
/// refusal or a reply that thinking used up becomes one line, as in the
/// Python provider. Error text comes from the API's `error.type` and
/// `error.message`, never from the request.
pub fn reply(status: u16, body: &[u8], model: &str, max_tokens: u32) -> Result<LlmReply, String> {
    let v: Value = serde_json::from_slice(body).map_err(|_| format!("Anthropic answered HTTP {status}, not JSON"))?;
    if !(200..300).contains(&status) || v["type"] == "error" {
        let kind = v["error"]["type"].as_str().unwrap_or("unknown");
        let message = v["error"]["message"].as_str().unwrap_or("");
        let message: String = message.chars().take(200).collect();
        return Err(format!("Anthropic error {status} {kind}: {message}")
            .trim_end_matches([' ', ':'])
            .to_string());
    }
    let text: String = v["content"]
        .as_array()
        .ok_or("Anthropic reply has no content")?
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    let n = |k: &str| v["usage"][k].as_u64().unwrap_or(0);
    let usage = Usage {
        input: n("input_tokens"),
        output: n("output_tokens"),
        cache_read: n("cache_read_input_tokens"),
        cache_write: n("cache_creation_input_tokens"),
    };
    let stop_reason = v["stop_reason"].as_str().map(str::to_string);
    if text.is_empty() {
        match stop_reason.as_deref() {
            // Thinking counts against max_tokens: it can use them all.
            Some("max_tokens") => {
                return Err(format!(
                    "{model} used all {max_tokens} tokens thinking; lower the effort"
                ));
            }
            Some("refusal") => return Err(format!("{model} declined this step")),
            _ => {}
        }
    }
    Ok(LlmReply {
        text,
        usage,
        stop_reason,
    })
}

/// Standard base64 with padding (the API's image `data`).
pub fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::Image;

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe]), "//4=");
    }

    #[test]
    fn the_body_caches_the_system_prompt_and_puts_the_image_first() {
        let req = LlmRequest {
            model: "claude-sonnet-5-5".into(),
            system: "sys".into(),
            cache_system: true,
            user: "Task: x".into(),
            image: Some(Image {
                bytes: b"jpg".to_vec(),
                mime: "image/jpeg".into(),
            }),
            max_tokens: 4000,
            effort: Some("medium".into()),
            stop_sequences: vec!["</invoke>".into()],
        };
        let v: Value = serde_json::from_slice(&body(&req)).unwrap();
        assert_eq!(v["system"][0]["cache_control"], json!({"type": "ephemeral"}));
        assert_eq!(v["messages"][0]["content"][0]["type"], "image");
        assert_eq!(v["messages"][0]["content"][0]["source"]["data"], "anBn");
        assert_eq!(v["messages"][0]["content"][1]["text"], "Task: x");
        assert_eq!(v["output_config"], json!({"effort": "medium"}));
        assert_eq!(v["stop_sequences"], json!(["</invoke>"]));
        assert_eq!(v["max_tokens"], 4000);
        assert!(v.get("stream").is_none());
    }

    #[test]
    fn replies_and_errors() {
        let ok = br#"{"type":"message","content":[{"type":"thinking","thinking":""},{"type":"text","text":"press #1\n"}],
            "stop_reason":"end_turn","usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":900,"cache_creation_input_tokens":0}}"#;
        let r = reply(200, ok, "m", 4000).unwrap();
        assert_eq!(r.text, "press #1\n");
        assert_eq!((r.usage.input, r.usage.output, r.usage.cache_read), (10, 5, 900));
        assert_eq!(r.stop_reason.as_deref(), Some("end_turn"));
        let err = br#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
        assert_eq!(
            reply(401, err, "m", 4000).unwrap_err(),
            "Anthropic error 401 authentication_error: invalid x-api-key"
        );
        let thought = br#"{"content":[{"type":"thinking","thinking":""}],"stop_reason":"max_tokens","usage":{}}"#;
        assert!(
            reply(200, thought, "m", 4000)
                .unwrap_err()
                .contains("used all 4000 tokens")
        );
        assert!(reply(502, b"<html>", "m", 1).unwrap_err().contains("HTTP 502"));
    }
}
