"""Anthropic Messages API (streaming SSE) over httpx."""

from __future__ import annotations

from typing import AsyncIterator, Sequence

from ._http import sse_json
from .base import Frame, Message, ProviderError, StreamTiming, ToolSpec

API_VERSION = "2023-06-01"
# Sonnet 5.5 sometimes writes tool calls as text (`<invoke name="press">`)
# in place of command lines (clients/android/TICKETS.md #19). The reply stops
# at the end of the first one: the line parser reads the block as one command
# line (`press #8`), and the planner loop says commands are plain lines only
# when it could not. Stopping at `<invoke` lost the command: on one blank
# page the model wrote the same block ten turns running.
STOP_SEQUENCES = ["</invoke>"]


def build_payload(
    model: str, messages: list[Message], images: Sequence[Frame], max_tokens: int, effort: str = ""
) -> dict:
    system = "\n\n".join(m.content for m in messages if m.role == "system")
    convo: list[dict] = []
    for m in messages:
        if m.role == "system":
            continue
        convo.append({"role": m.role, "content": [{"type": "text", "text": m.content}]})
    if images:
        if not convo or convo[-1]["role"] != "user":
            convo.append({"role": "user", "content": []})
        blocks = [
            {"type": "image", "source": {"type": "base64", "media_type": f.mime, "data": f.b64()}} for f in images
        ]
        # Images before the text of the last user turn, as Anthropic recommends.
        convo[-1]["content"] = blocks + convo[-1]["content"]
    payload = {
        "model": model,
        "max_tokens": max_tokens,
        "messages": convo,
        "stream": True,
        "stop_sequences": STOP_SEQUENCES,
    }
    if system:
        # The system prompt is the same for every step of every task: cache it
        # (a cache read costs a tenth of fresh input). Shorter than the model's
        # minimum cacheable prefix, it is simply not cached.
        payload["system"] = [{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}]
    if effort:
        payload["output_config"] = {"effort": effort}
    return payload


class AnthropicProvider:
    supports_images = True
    supports_audio_in = False

    def __init__(self, model: str, api_key: str | None, base_url: str, effort: str = ""):
        self.model = model
        self.effort = effort
        self.name = f"anthropic:{model}"
        self._key = api_key
        self.base_url = base_url
        self.timing = StreamTiming()

    async def stream(
        self,
        messages: list[Message],
        *,
        images: Sequence[Frame] = (),
        tools: Sequence[ToolSpec] = (),
        max_tokens: int = 800,
    ) -> AsyncIterator[str]:
        if not self._key:
            raise ProviderError("no Anthropic API key (set ANTHROPIC_API_KEY)")
        self.timing = StreamTiming()
        headers = {"x-api-key": self._key, "anthropic-version": API_VERSION, "content-type": "application/json"}
        payload = build_payload(self.model, messages, images, max_tokens, self.effort)
        wrote = False
        stop_reason = None
        async for ev in sse_json(
            f"{self.base_url}/messages", headers=headers, payload=payload, timing=self.timing, base_url=self.base_url
        ):
            kind = ev.get("type")
            if kind == "content_block_delta":
                delta = ev.get("delta")
                if not isinstance(delta, dict):
                    raise ProviderError("Anthropic sent an invalid content block delta")
                if delta.get("type") != "text_delta":
                    continue
                text = delta.get("text")
                if not isinstance(text, str):
                    raise ProviderError("Anthropic sent an invalid content block delta")
                if text:
                    wrote = True
                    self.timing.mark_token()
                    yield text
            elif kind == "message_start":
                usage = ev.get("message", {}).get("usage", {})
                self.timing.input_tokens = usage.get("input_tokens")
                self.timing.cache_read_tokens = usage.get("cache_read_input_tokens")
                self.timing.cache_write_tokens = usage.get("cache_creation_input_tokens")
            elif kind == "message_delta":
                self.timing.output_tokens = ev.get("usage", {}).get("output_tokens")
                stop_reason = (ev.get("delta") or {}).get("stop_reason") or stop_reason
                self.timing.stop_reason = stop_reason
            elif kind == "error":
                raise ProviderError(f"Anthropic error: {ev.get('error', {}).get('type', 'unknown')}")
            elif kind == "message_stop":
                self.timing.mark_done()
                if not wrote and stop_reason == "max_tokens":
                    # Thinking counts against max_tokens: it can use them all.
                    raise ProviderError(
                        f'{self.model} used all {max_tokens} tokens thinking; set anthropic_effort = "low"'
                    )
                if not wrote and stop_reason == "refusal":
                    raise ProviderError(f"{self.model} declined this step")
                return
        raise ProviderError("Anthropic stream ended before message_stop")


def create(model: str, config) -> AnthropicProvider:
    return AnthropicProvider(
        model, config.api_key("anthropic"), config.base_url("anthropic"), getattr(config, "anthropic_effort", "")
    )
