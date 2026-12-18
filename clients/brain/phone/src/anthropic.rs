//! The Anthropic Messages API as bytes in and bytes out: the request body and
//! headers for an [`LlmRequest`], and the reply's server-sent events read as
//! they arrive ([`Sse`]). The app sends them with its own HTTP client. This
//! follows `freefall/providers/anthropic.py` and `_http.py`'s `sse_json`.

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

/// The JSON body for `req`, streamed.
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
        "stream": true,
    });
    if !req.stop_sequences.is_empty() {
        body["stop_sequences"] = json!(req.stop_sequences);
    }
    if let Some(effort) = req.effort.as_deref().filter(|e| !e.is_empty()) {
        body["output_config"] = json!({"effort": effort});
    }
    body.to_string().into_bytes()
}

/// A streamed reply, read as its bytes arrive: [`Sse::feed`] each piece of
/// the body and get the reply's new text; [`Sse::finish`] at the end. As the
/// Python provider: text deltas only (thinking is left out), usage from
/// `message_start` and `message_delta`, an `error` event fails the reply.
#[derive(Debug, Default)]
pub struct Sse {
    /// Bytes of a line not ended yet.
    line: Vec<u8>,
    /// The `data:` lines of the event being read.
    data: Vec<String>,
    model: String,
    max_tokens: u32,
    text: String,
    usage: Usage,
    stop_reason: Option<String>,
    stopped: bool,
}

impl Sse {
    pub fn new(model: &str, max_tokens: u32) -> Sse {
        Sse {
            model: model.into(),
            max_tokens,
            ..Sse::default()
        }
    }

    /// Read `bytes`; the reply text they complete, in order (often empty).
    pub fn feed(&mut self, bytes: &[u8]) -> Result<String, String> {
        let mut out = String::new();
        for &b in bytes {
            if b != b'\n' {
                self.line.push(b);
                continue;
            }
            let mut line = std::mem::take(&mut self.line);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line);
            if line.is_empty() {
                self.event(&mut out)?;
            } else if let Some(data) = line.strip_prefix("data:") {
                self.data.push(data.strip_prefix(' ').unwrap_or(data).to_string());
            }
        }
        Ok(out)
    }

    /// One event's data, at its blank line.
    fn event(&mut self, out: &mut String) -> Result<(), String> {
        if self.data.is_empty() {
            return Ok(());
        }
        let raw = std::mem::take(&mut self.data).join("\n");
        let Ok(ev) = serde_json::from_str::<Value>(&raw) else {
            return Ok(()); // not JSON: skipped, as sse_json does
        };
        let n = |v: &Value, k: &str| v[k].as_u64();
        match ev["type"].as_str() {
            Some("content_block_delta") => {
                let delta = &ev["delta"];
                if !delta.is_object() {
                    return Err("Anthropic sent an invalid content block delta".into());
                }
                if delta["type"] == "text_delta" {
                    let text = delta["text"]
                        .as_str()
                        .ok_or("Anthropic sent an invalid content block delta")?;
                    self.text.push_str(text);
                    out.push_str(text);
                }
            }
            Some("message_start") => {
                let u = &ev["message"]["usage"];
                self.usage.input = n(u, "input_tokens").unwrap_or(0);
                self.usage.cache_read = n(u, "cache_read_input_tokens").unwrap_or(0);
                self.usage.cache_write = n(u, "cache_creation_input_tokens").unwrap_or(0);
            }
            Some("message_delta") => {
                if let Some(output) = n(&ev["usage"], "output_tokens") {
                    self.usage.output = output;
                }
                if let Some(reason) = ev["delta"]["stop_reason"].as_str() {
                    self.stop_reason = Some(reason.to_string());
                }
            }
            Some("error") => {
                let kind = ev["error"]["type"].as_str().unwrap_or("unknown");
                let message: String = ev["error"]["message"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(200)
                    .collect();
                return Err(format!("Anthropic error {kind}: {message}")
                    .trim_end_matches([' ', ':'])
                    .to_string());
            }
            Some("message_stop") => self.stopped = true,
            _ => {}
        }
        Ok(())
    }

    /// The reply once the body ended, or why there is none: a stream cut
    /// before `message_stop`, or no text because thinking used every token
    /// or the model refused.
    pub fn finish(mut self) -> Result<LlmReply, String> {
        if !self.line.is_empty() {
            self.feed(b"\n")?;
        }
        self.event(&mut String::new())?;
        if !self.stopped {
            return Err("Anthropic stream ended before message_stop".into());
        }
        if self.text.is_empty() {
            match self.stop_reason.as_deref() {
                Some("max_tokens") => {
                    return Err(format!(
                        "{} used all {} tokens thinking; lower the effort",
                        self.model, self.max_tokens
                    ));
                }
                Some("refusal") => return Err(format!("{} declined this step", self.model)),
                _ => {}
            }
        }
        Ok(self.partial())
    }

    /// What came so far: for a reply the reader stopped.
    pub fn partial(&self) -> LlmReply {
        LlmReply {
            text: self.text.clone(),
            usage: self.usage,
            stop_reason: if self.stopped { self.stop_reason.clone() } else { None },
        }
    }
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
        assert_eq!(v["stream"], true);
    }

    /// A reply as Anthropic streams it, cut into `n`-byte pieces.
    fn sse(pieces: usize, events: &[&str]) -> (Sse, Vec<String>) {
        let body: String = events
            .iter()
            .map(|e| format!("event: x\r\ndata: {e}\r\n\r\n"))
            .collect();
        let mut sse = Sse::new("m", 4000);
        let mut texts = Vec::new();
        for piece in body.as_bytes().chunks(pieces) {
            texts.push(sse.feed(piece).unwrap());
        }
        (sse, texts)
    }

    const STREAM: &[&str] = &[
        r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":900,"cache_creation_input_tokens":3,"output_tokens":1}}}"#,
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}"#,
        r#"{"type":"ping"}"#,
        r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"press #1\npre"}}"#,
        r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"ss #2 ✓\n"}}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"stop_sequence"},"usage":{"output_tokens":42}}"#,
        r#"{"type":"message_stop"}"#,
    ];

    #[test]
    fn a_stream_gives_its_text_as_it_comes() {
        for size in [1, 7, 4096] {
            let (sse, texts) = sse(size, STREAM);
            assert_eq!(texts.concat(), "press #1\npress #2 ✓\n", "{size}-byte pieces");
            let r = sse.finish().unwrap();
            assert_eq!(r.text, "press #1\npress #2 ✓\n");
            assert_eq!(
                r.usage,
                Usage {
                    input: 10,
                    output: 42,
                    cache_read: 900,
                    cache_write: 3
                }
            );
            assert_eq!(r.stop_reason.as_deref(), Some("stop_sequence"));
        }
        // The first line is out before the reply ends.
        let (_, texts) = sse(4096, &STREAM[..5]);
        assert_eq!(texts.concat(), "press #1\npre");
    }

    #[test]
    fn a_stream_read_part_way_keeps_what_came() {
        let (sse, _) = sse(4096, &STREAM[..5]);
        let r = sse.partial();
        assert_eq!(r.text, "press #1\npre");
        assert_eq!(r.usage.input, 10);
        assert_eq!(r.stop_reason, None);
        assert_eq!(sse.finish().unwrap_err(), "Anthropic stream ended before message_stop");
    }

    #[test]
    fn stream_errors() {
        let mut s = Sse::new("m", 4000);
        let err = s
            .feed(b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n")
            .unwrap_err();
        assert_eq!(err, "Anthropic error overloaded_error: Overloaded");
        let (thought, _) = sse(
            4096,
            &[
                STREAM[0],
                r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":4000}}"#,
                STREAM[7],
            ],
        );
        assert!(thought.finish().unwrap_err().contains("used all 4000 tokens"));
        let (refused, _) = sse(
            4096,
            &[
                r#"{"type":"message_delta","delta":{"stop_reason":"refusal"}}"#,
                STREAM[7],
            ],
        );
        assert_eq!(refused.finish().unwrap_err(), "m declined this step");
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
