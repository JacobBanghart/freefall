//! The phone brain's model: Anthropic's Messages API through ferrotwin-http
//! (Android's own HTTP client), streamed. The brain builds the request and
//! reads the server-sent events (freefall-phone-brain's `anthropic`); this
//! carries the bytes, and hands the reply's text to the planner as it comes.
//! The key is in the `x-api-key` header and nowhere else: never logged,
//! never in an error.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use ferrotwin_http::{Request, StreamEvent};
use freefall_phone_brain::anthropic::{self, Sse};
use freefall_phone_brain::{Llm, LlmReply, LlmRequest};

/// A planner turn thinks, then writes a few lines: well under this.
const TIMEOUT: Duration = Duration::from_secs(120);

pub struct Claude {
    key: String,
}

impl Claude {
    pub fn new(key: String) -> Claude {
        Claude { key }
    }
}

impl Llm for Claude {
    fn stream(&self, req: LlmRequest, on_text: &mut dyn FnMut(&str) -> bool) -> Result<LlmReply, String> {
        let body = anthropic::body(&req);
        let mut request = Request::post(anthropic::URL, "application/json", body);
        for (name, value) in anthropic::headers(&self.key) {
            if name != "content-type" {
                request = request.header(name, &value);
            }
        }
        request.timeout_ms = TIMEOUT.as_millis() as u32;
        let (tx, rx) = mpsc::channel();
        // The planner's no (a refused line, a stop): the connection closes.
        let reading = Arc::new(AtomicBool::new(true));
        let still = reading.clone();
        ferrotwin_http::stream(request, move |event| tx.send(event).is_ok() && still.load(Ordering::Acquire));
        let next = || {
            // Between two pieces; a little past the client's own timeout, which answers first.
            rx.recv_timeout(TIMEOUT + Duration::from_secs(10))
                .map_err(|_| "Anthropic: no answer".to_string())
        };
        let status = match next()? {
            StreamEvent::Head { status, .. } => status,
            StreamEvent::Failed(e) => return Err(format!("Anthropic: {e}")),
            _ => return Err("Anthropic: a reply without a head".into()),
        };
        if !(200..300).contains(&status) {
            // An API error is one JSON body: read it whole.
            let mut body = Vec::new();
            loop {
                match next()? {
                    StreamEvent::Chunk(c) => body.extend(c),
                    StreamEvent::Failed(e) => return Err(format!("Anthropic: {e}")),
                    _ => break,
                }
            }
            return anthropic::reply(status, &body, &req.model, req.max_tokens);
        }
        let mut sse = Sse::new(&req.model, req.max_tokens);
        loop {
            match next()? {
                StreamEvent::Chunk(c) => {
                    let text = sse.feed(&c)?;
                    if !text.is_empty() && !on_text(&text) {
                        reading.store(false, Ordering::Release);
                        return Ok(sse.partial());
                    }
                }
                StreamEvent::End => return sse.finish(),
                StreamEvent::Failed(e) => return Err(format!("Anthropic: {e}")),
                StreamEvent::Head { .. } => {}
            }
        }
    }
}

impl std::fmt::Debug for Claude {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Claude { key: [hidden] }")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_platform_client_it_fails_and_hides_the_key() {
        let claude = Claude::new("sk-test-secret".into());
        let err = claude
            .complete(LlmRequest {
                model: "claude-sonnet-5-5".into(),
                system: "s".into(),
                cache_system: true,
                user: "u".into(),
                image: None,
                max_tokens: 10,
                effort: None,
                stop_sequences: Vec::new(),
            })
            .unwrap_err();
        assert!(err.starts_with("Anthropic: "), "{err}");
        assert!(!err.contains("sk-test") && !format!("{claude:?}").contains("sk-test"));
    }
}
