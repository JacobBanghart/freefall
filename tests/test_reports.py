"""Problem reports (server/reports.py): report_cmd gets a report on stdin."""

import asyncio
import json
import sys
from types import SimpleNamespace

from freefall.config import CWD_CONFIG_UNTRUSTED, Config
from freefall.live.agent import LiveAgent
from freefall.live.base import LiveEvent
from freefall.live.fake import FakeLiveBackend
from freefall.server import reports
from freefall.server.session import Session

# Appends each report it reads on stdin to the file named by its argument.
APPEND = "import sys, json; open(sys.argv[1], 'a').write(json.dumps(sys.stdin.read()) + '\\n')"


def sent(path) -> list[str]:
    return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []


def recorder(path) -> list[str]:
    return [sys.executable, "-c", APPEND, str(path)]


def test_a_report_reaches_the_command_once_per_failure_with_keys_scrubbed(tmp_path, monkeypatch):
    monkeypatch.setenv("ANTHROPIC_API_KEY", "sk-ant-api03-" + "x" * 40)
    out = tmp_path / "reports.txt"

    async def run():
        r = reports.Reporter(recorder(out))
        text = reports.describe(
            "task stopped",
            task="add toilet paper to my cart",
            outcome="Task stopped: command failed or denied",
            lines=["press #5 (ok)", "press enter (denied: the focused element is unknown (not confirmed))"],
            platform="android",
            mode="drive",
            provider="anthropic:claude-sonnet-5-5",
            run_record="/runs/s_1.jsonl (session s_1)",
        )
        assert r.send(text + " key sk-ant-api03-" + "x" * 40, key="stopped|denied")
        assert not r.send(text, key="stopped|denied")  # the same failure again: not sent twice
        assert r.send("[Freefall report: user report]", key="")  # a user's own report always goes
        await r.drain()

    asyncio.run(run())
    got = sorted(sent(out), key=len, reverse=True)  # each runs its own process: either can land first
    assert len(got) == 2
    assert "Task: add toilet paper to my cart" in got[0]
    assert "press enter (denied: the focused element is unknown" in got[0]
    assert "Run record: /runs/s_1.jsonl" in got[0] and "run-as dev.freefall.android" in got[0]
    assert "x" * 40 not in got[0]


def test_a_failing_command_never_breaks_the_session(tmp_path):
    async def run():
        r = reports.Reporter([sys.executable, "-c", "import sys; sys.exit(3)"])
        assert r.send("[Freefall report: task error]")
        await r.drain()
        missing = reports.Reporter([str(tmp_path / "no-such-program")])
        assert missing.send("[Freefall report: task error]")
        await missing.drain()

    asyncio.run(run())


def test_report_cmd_is_off_by_default_and_never_from_a_working_directory_config():
    assert Config().report_cmd == []
    assert "report_cmd" in CWD_CONFIG_UNTRUSTED


def test_a_session_reports_with_the_lines_that_ran(tmp_path):
    out = tmp_path / "reports.txt"

    async def run():
        s = Session(Config(provider="fake:scripted", decider="local", report_cmd=recorder(out)))
        s.platform, s.mode = "android", "drive"
        brain = SimpleNamespace(
            confirmed=['type #2 "paper towels" (error: accessibility: refused)'],
            asked=["press enter (the focused element is unknown)"],
        )
        assert s.report("task stopped", task="add paper towels", outcome="Task stopped", brain=brain)
        await s.reporter.drain()
        await s.close()

    asyncio.run(run())
    (text,) = sent(out)
    assert text.startswith("[Freefall report: task stopped]")
    assert 'type #2 "paper towels" (error: accessibility: refused)' in text
    assert "Where: android, drive mode, fake:scripted" in text
    assert "had to approve (why the gate asked):\n  press enter (the focused element is unknown)" in text


def test_live_offers_report_only_when_reports_are_on_and_sends_the_users_words(tmp_path):
    out = tmp_path / "reports.txt"

    async def run(cmd):
        s = Session(Config(provider="fake:scripted", decider="local", live_provider="fake:fixture", report_cmd=cmd))
        backend = FakeLiveBackend()
        agent = LiveAgent(s, backend, None, None, delegate_all=True)
        await agent.start()
        await agent.close()
        result = None
        if cmd:
            s.tasks.add("open Instacart")
            await agent._on_event(
                LiveEvent("tool_call", name="report", args={"text": "it tapped the wrong item"}, call_id="r1")
            )
            await asyncio.gather(*list(agent.tasks))
            result = agent._answered.get("r1")
            await s.reporter.drain()
        await s.close()
        return backend, result

    off, _ = asyncio.run(run([]))
    assert "report" not in off.tools and "call report" not in off.system
    on, result = asyncio.run(run(recorder(out)))
    assert "report" in on.tools and "call report" in on.system
    assert result == {"ok": True, "note": "reported"}
    (text,) = sent(out)
    assert "User says: it tapped the wrong item" in text and "Task: open Instacart" in text


def test_a_missed_open_recovers_in_drive_mode_with_the_phones_closest_names():
    from freefall.server.dispatch import recoverable

    hint = recoverable('open_not_found: no app named "Google Keep"; closest: Keep Notes, Google', "drive")
    assert hint.startswith('no app named "Google Keep"; closest: Keep Notes, Google. no app or folder')
    assert recoverable("open_not_found", "drive").startswith("no app or folder has that name")
    assert recoverable("no_target_app", "drive") is None  # other refusals still stop a Drive task
    assert recoverable("off_target_element", "background")


def test_live_remembers_a_note_the_user_just_said_for_the_app_in_front(tmp_path):
    async def run():
        s = Session(
            Config(provider="fake:scripted", decider="local", live_provider="fake:fixture", data_dir=str(tmp_path))
        )
        s.state["frontmost_app"] = "Instacart"
        backend = FakeLiveBackend()
        agent = LiveAgent(s, backend, None, None, delegate_all=True)
        await agent.start()
        await agent.close()
        args = {"note": "The unnamed button next to a product adds it to the cart"}
        too_early = await agent.tool_remember(**args)  # nothing heard from the user yet
        await agent._on_event(LiveEvent("transcript_in", text="remember that in Instacart...", final=True))
        saved = await agent.tool_remember(**args)
        await s.close()
        return backend, too_early, saved

    backend, too_early, saved = asyncio.run(run())
    assert "remember" in backend.tools and "call remember" in backend.system
    assert too_early["ok"] is False
    assert saved == {"ok": True, "app": "Instacart", "notes": 1}
    from freefall.app_notes import AppNotes

    assert AppNotes.in_data_dir(tmp_path).for_app("instacart") == (
        "Instacart",
        ["The unnamed button next to a product adds it to the cart"],
    )
