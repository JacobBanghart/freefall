"""The phone brain's planner prompt is the Python brain's, byte for byte.

clients/brain/phone (the on-phone brain, clients/android/TICKETS.md #12)
compiles in the Android goal prompt as the Python brain renders it for an
Android session: platform android, android_prompt = "goal", the Freefall app
as client, no drawing (the Android client has no `draw` capability), pixels.
goal_prompt.txt is that prompt without the element commands and
element_prompt.txt the part a turn with an element table adds;
prompt_ids.txt has the run record's prompt_id of each (sha256, 8 hex), so
`freefall runs-stats` groups phone runs with devbox runs on the same prompt.
live_voice.json is Live's voice-only prompt (live_delegate) and its say and
task tools, as the phone brain's Live sends them to Gemini.

A prompt change fails here until the files are rendered again:
    .venv/bin/python tests/test_phone_prompt_parity.py --write
"""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path

from freefall.brain.prompt import system_prompt
from freefall.live.agent import VOICE_TOOLS, voice_prompt

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / "clients/brain/phone/src"


def prompt(elements: bool) -> str:
    return system_prompt(platform="android", style="goal", app_client=True, draw=False, elements=elements)


def prompt_id(text: str) -> str:
    return hashlib.sha256(text.encode()).hexdigest()[:8]


def live_voice() -> str:
    tools = [{"name": t.name, "description": t.description, "parameters": t.parameters} for t in VOICE_TOOLS]
    return json.dumps({"prompt": voice_prompt("android"), "tools": tools}, indent=1, ensure_ascii=False) + "\n"


def rendered() -> dict[str, str]:
    plain, with_elements = prompt(False), prompt(True)
    assert with_elements.startswith(plain), "the element section is no longer appended to the prompt"
    return {
        "goal_prompt.txt": plain,
        "element_prompt.txt": with_elements[len(plain) :],
        "prompt_ids.txt": f"{prompt_id(plain)}\n{prompt_id(with_elements)}\n",
        "live_voice.json": live_voice(),
    }


def test_phone_prompt_matches_the_python_prompt() -> None:
    for name, text in rendered().items():
        assert (SRC / name).read_text(encoding="utf-8") == text, (
            f"clients/brain/phone/src/{name} drifted from the Python prompt: "
            "run .venv/bin/python tests/test_phone_prompt_parity.py --write"
        )


if __name__ == "__main__":
    if sys.argv[1:] != ["--write"]:
        sys.exit("usage: test_phone_prompt_parity.py --write")
    for name, text in rendered().items():
        (SRC / name).write_text(text, encoding="utf-8")
        print(f"wrote {SRC / name}")


def test_the_closing_report_prompt_matches():
    """The phone brain asks for the same closing report (planner.rs)."""
    import re

    from freefall.brain.loop import CLOSING_REPORT_PROMPT

    src = (SRC / "planner.rs").read_text(encoding="utf-8")
    m = re.search(r'pub const CLOSING_REPORT_PROMPT: &str = "((?:[^"\\]|\\.)*)";', src, re.S)
    assert m, "planner.rs has no CLOSING_REPORT_PROMPT"
    rust = re.sub(r"\\\n\s*", "", m.group(1)).replace('\\"', '"')
    assert rust == CLOSING_REPORT_PROMPT
