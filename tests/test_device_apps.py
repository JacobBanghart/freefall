"""The phone's app names reach the planner and Live, and a name that is none
of them goes to the planner instead of a search that can only miss."""

import asyncio
import re
from pathlib import Path

import pytest

from freefall import device_apps
from test_instant import NoNetwork, client

APPS = ["Discord", "Gmail", "T3 Code"]
SRC = Path(__file__).resolve().parents[1] / "clients/brain/phone/src/context.rs"


def test_names_are_one_line_each_and_never_repeat():
    assert device_apps.clean_apps(None) == []
    assert device_apps.clean_apps(["T3 Code", " Do\nthis  now ", "", "T3 Code"]) == ["T3 Code", "Do this now"]
    assert len(device_apps.clean_apps([f"App {i}" for i in range(999)])) == device_apps.MAX_APPS
    for bad in ("T3 Code", [1]):
        with pytest.raises(ValueError):
            device_apps.clean_apps(bad)


def test_only_a_name_the_phone_has_opens_without_the_planner(monkeypatch):
    NoNetwork(monkeypatch)

    async def run():
        async with client("drive") as (_, s):
            s.apps = APPS
            started = []
            monkeypatch.setattr(s, "start_instant", lambda text, *a, **k: started.append(text))

            class Planned(Exception):
                pass

            def planned(*a, **k):
                raise Planned

            monkeypatch.setattr(s, "require_key", planned)
            await s.start("open up the T3 Code app", user=True)
            await s.start("open mail", user=True)  # part of Gmail
            await s.start("open github.com", user=True)
            with pytest.raises(Planned):
                await s.start("open tea tree code", user=True)
            assert started == ["open up the T3 Code app", "open mail", "open github.com"]
            s.apps = []  # a client that sends no list: as before
            await s.start("open tea tree code", user=True)
            assert started[-1] == "open tea tree code"

    asyncio.run(run())


def test_the_planner_gets_the_names_and_the_run_log_does_not(monkeypatch):
    NoNetwork(monkeypatch)

    async def run():
        async with client("drive") as (_, s):
            s.apps = APPS
            b = s.brain(planning=True, model=object())
            hint = device_apps.planner_hint(APPS)
            assert hint in b.hints and hint in b.private_hints
            assert '"Discord", "Gmail", "T3 Code"' in hint

    asyncio.run(run())


def test_the_phone_brain_says_the_same():
    src = re.sub(r"\\\n\s*", "", SRC.read_text(encoding="utf-8"))
    for text in (device_apps.planner_hint([]), device_apps.voice_line([])):
        head, tail = text.replace("\n", "\\n").split("): . ")
        assert f'"{head}): {{}}. {tail}"' in src
