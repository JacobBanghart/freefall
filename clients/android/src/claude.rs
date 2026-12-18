//! The phone brain's model: Anthropic's Messages API through ferrotwin-http
//! (Android's own HTTP client). The brain builds the request and reads the
//! reply (freefall-phone-brain's `anthropic`); this only carries the bytes.
//! The key is in the `x-api-key` header and nowhere else: never logged,
//! never in an error.

use std::sync::mpsc;
use std::time::Duration;

use ferrotwin_http::Request;
use freefall_phone_brain::anthropic;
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
    fn complete(&self, req: LlmRequest) -> Result<LlmReply, String> {
        let body = anthropic::body(&req);
        let mut request = Request::post(anthropic::URL, "application/json", body);
        for (name, value) in anthropic::headers(&self.key) {
            if name != "content-type" {
                request = request.header(name, &value);
            }
        }
        request.timeout_ms = TIMEOUT.as_millis() as u32;
        let (tx, rx) = mpsc::channel();
        ferrotwin_http::send(request, move |r| {
            let _ = tx.send(r);
        });
        // A little past the client's own timeout, which answers first.
        let response = rx
            .recv_timeout(TIMEOUT + Duration::from_secs(10))
            .map_err(|_| "Anthropic: no answer".to_string())?
            .map_err(|e| format!("Anthropic: {e}"))?;
        anthropic::reply(response.status, &response.body, &req.model, req.max_tokens)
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
