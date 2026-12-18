//! The model behind a trait. The brain never talks HTTP itself: the app
//! provides the client (ferrotwin-http on Android), tests a scripted fake.
//! Replies stream: the planner runs each command line as soon as it ends,
//! as the devbox brain does.

/// One screenshot (or other picture) for the model.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub bytes: Vec<u8>,
    /// "image/jpeg" or "image/png".
    pub mime: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LlmRequest {
    pub model: String,
    pub system: String,
    /// The system prompt is the same on every turn of every task: a cache
    /// breakpoint after it (Anthropic: cache_control ephemeral) makes later
    /// turns read it from cache at a tenth of the price (TICKETS.md #4).
    pub cache_system: bool,
    pub user: String,
    /// Sent before the user text, as Anthropic recommends.
    pub image: Option<Image>,
    pub max_tokens: u32,
    /// `output_config.effort` ("low", "medium", ...); None: the model's default.
    pub effort: Option<String>,
    pub stop_sequences: Vec<String>,
}

/// Token counts as the run record keeps them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LlmReply {
    /// The reply's text blocks, joined (thinking blocks left out).
    pub text: String,
    pub usage: Usage,
    /// "end_turn", "max_tokens", "stop_sequence", ...
    pub stop_reason: Option<String>,
}

/// A blocking, streamed model call. An error is one line for the user and
/// the run record: it must never carry the API key.
pub trait Llm {
    /// The reply as it arrives: `on_text` gets each new piece of its text, in
    /// order, and answers whether to go on reading. False closes the stream:
    /// the reply then holds what came before (its usage as far as it was
    /// told, no stop reason), as the devbox brain stops reading a reply whose
    /// line was refused.
    fn stream(&self, req: LlmRequest, on_text: &mut dyn FnMut(&str) -> bool) -> Result<LlmReply, String>;

    /// The whole reply (the done check reads it whole).
    fn complete(&self, req: LlmRequest) -> Result<LlmReply, String> {
        self.stream(req, &mut |_| true)
    }
}

impl<L: Llm + ?Sized> Llm for Box<L> {
    fn stream(&self, req: LlmRequest, on_text: &mut dyn FnMut(&str) -> bool) -> Result<LlmReply, String> {
        (**self).stream(req, on_text)
    }
}
