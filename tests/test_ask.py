"""`ask "question"`: the model checks with the user in the middle of a task.
The run waits on the Approve/Deny prompt, then goes on with the answer: the
task doesn't end, so the user needn't start it again for the next step."""

import asyncio

from freefall.commands import Rejected, describe_command, parse_line
from freefall.config import Config
from freefall.decide import get_decider

from test_brain import make


def _brain(scripts, answers):
    asked = []

    async def confirm(cmd, verdict):
        asked.append(describe_command(cmd))
        return answers.pop(0)

    brain, provider, backend, _ = make(
        scripts, decider=get_decider("local", Config()), dry_run=False, app_response_timeout_s=0.01, max_turns=4
    )
    brain.gate.live = True
    brain.gate.confirm = confirm
    return brain, provider, backend, asked


def test_a_yes_goes_on_to_the_next_step_in_the_same_task():
    brain, provider, backend, asked = _brain(
        ['ask "Turn off Block slurs?"\nclick 10 10\n', "click 640 400\n", 'done "Block slurs is off"\n'], [True]
    )
    waits = []
    brain.extend_deadline = waits.append
    result = asyncio.run(brain.run("apply the guide, ask me before each change"))
    assert asked == ["Turn off Block slurs?"]  # the card shows the question itself
    assert result.status == "done" and result.summary == "Block slurs is off"
    # The line after ask in its turn waited; the next turn ran after the yes.
    assert any("click 10 10 (skipped: it waits for the answer to ask)" in c for c in brain.confirmed)
    assert any("click 640 400 (ok" in c for c in brain.confirmed)
    assert 'ask "Turn off Block slurs?" (the user answered yes)' in brain.confirmed
    assert len(waits) == 1


def test_a_no_skips_that_change_but_the_task_goes_on():
    brain, provider, backend, asked = _brain(['ask "Turn off Block slurs?"\n', 'done "left Block slurs on"\n'], [False])
    result = asyncio.run(brain.run("apply the guide, ask me before each change"))
    assert result.status == "done"
    assert any("answered no" in c for c in brain.confirmed)


def test_ask_needs_a_question():
    assert parse_line('ask "Turn off Block slurs?"').verb == "ask"
    assert isinstance(parse_line('ask ""'), Rejected)


def test_a_no_over_the_wire_does_not_stop_a_session_run(monkeypatch):
    """Over a session (the phone), a no to `ask` once stopped the whole run as a denied line."""
    from test_background_recovery import planner
    from test_server import ack, client, send, until

    from brain_host import as_brain_host

    as_brain_host(monkeypatch, "macos")
    seen = []
    planner(monkeypatch, [['ask "Turn on Dark theme?"'], ['open "Safari"', 'done "left dark theme alone"']], seen)

    async def run():
        async with client("background", platform="macos") as (ws, s):
            s.cfg.provider = "openrouter:test/planner"
            await send(ws, "input.text.append", text="turn on dark theme, ask me first")
            q = await until(ws, "confirm.request")
            await send(ws, "confirm.reply", confirm_id=q["confirm_id"], approved=False)
            nxt = (await until(ws, "computer.commands"))["cmds"][0]
            assert nxt["line"] == 'open "Safari"'
            await ack(ws, nxt)
            last = (await until(ws, "computer.commands"))["cmds"][0]
            await ack(ws, last)
            await until(ws, "task.updated", state="done")

    asyncio.run(run())
    assert "they answered no" in seen[1][1]
