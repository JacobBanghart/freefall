"""Repeat detection also applies to failed completion checks and app sessions (#95)."""

import asyncio

import pytest

from freefall.config import Config
from freefall.providers.fake import FakeProvider
from freefall.server.session import Session
from freefall.types import Frame
from test_brain import _clicks, _live, _screen_moves_after_each_action


def _planner_calls(provider) -> int:
    """Model calls that planned a turn: not the closing report a stuck or
    out-of-steps run asks for."""
    from freefall.brain.loop import CLOSING_REPORT_PROMPT

    return sum(1 for c in provider.calls if c["messages"][0].content != CLOSING_REPORT_PROMPT)


@pytest.mark.parametrize("limit", [3, 6])
def test_a_failed_done_check_does_not_reset_repeated_clicks(limit):
    brain, provider, backend, _ = _live('click 746 519\ndone "opened"\n', max_turns=limit)
    result = asyncio.run(brain.run("open the video"))
    assert result.status == "stuck" and result.turns == 3
    assert _clicks(backend) == 2 and _planner_calls(provider) == 3
    assert "click 746 519" in result.error
    feedback = provider.calls[2]["messages"][1].content
    # The click changed nothing, so done was refused before the verifier (public #624).
    assert "changed nothing on screen" in feedback and "exactly the same actions" in feedback


def test_a_failed_verifier_check_does_not_reset_repeated_actions():
    """Typing is outside the no-change check: the verifier refuses the done."""
    brain, provider, backend, _ = _live('type "video"\ndone "opened"\n', max_turns=6)
    result = asyncio.run(brain.run("open the video"))
    assert result.status == "stuck" and result.turns == 3 and _planner_calls(provider) == 3
    feedback = provider.calls[2]["messages"][1].content
    assert "Verifier thinks" in feedback and "exactly the same actions" in feedback


def test_shorter_third_attempt_reports_only_the_skipped_prefix():
    pair = "click 1 1\nclick 20 20\n"
    brain, _, backend, _ = _live([pair, pair, "click 1 1\n"])
    result = asyncio.run(brain.run("select"))
    assert result.status == "stuck" and _clicks(backend) == 4
    assert "third attempt" in result.error and "click 1 1" in result.error and "click 20 20" not in result.error


def test_retries_with_a_changed_screen_can_make_progress():
    brain, _, backend, _ = _live('click 746 519\ndone "finished"\n', max_turns=4)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("finish the setup wizard"))
    assert result.status == "unverified" and _clicks(backend) == 4


def test_a_failed_done_check_does_not_settle_twice():
    brain, _, _, _ = _live('click 746 519\ndone "opened"\n', max_turns=2)
    calls = []

    async def settle():
        calls.append(True)

    brain._settle = settle
    result = asyncio.run(brain.run("open the video"))
    assert result.status == "unverified" and len(calls) == 2


@pytest.mark.parametrize("verb", ["type", "write"])
def test_stuck_error_omits_typed_text(verb):
    # Regression suggested by @5aranx in #274. Keep comparison on the original lines.
    brain, _, _, _ = _live(f'click 1 1\n{verb} "sample message"\n')
    result = asyncio.run(brain.run("fill the box"))
    assert result.status == "stuck" and "click 1 1" in result.error
    assert "type [redacted]" in result.error and "sample message" not in result.error


def test_different_text_after_two_attempts_is_still_a_new_action():
    brain, _, backend, _ = _live(['type "one"\n', 'type "one"\n', 'type "two"\n'], max_turns=3)
    asyncio.run(brain.run("fill the box"))
    assert [e.text for e in backend.posted if e.kind == "unicode"] == ["one", "one", "two"]


@pytest.mark.parametrize("rest", ["", 'click 30 10\ndone "selected"\n'])
def test_app_skips_just_the_repeated_line_and_finishes_the_check(rest):
    async def run():
        s = Session(Config(provider="fake", decider="fake"))
        s.local = False
        s.ring.push(Frame(b"test", 80, 60, 0))
        sent, started, finished = [], [], []

        async def emit(kind, **data):
            if kind == "computer.safety.started":
                started.append(data["cmd_id"])
            if kind == "computer.safety.finished":
                finished.append((data["cmd_id"], data["outcome"]))

        async def request(key, kind, timeout, *, cmds):
            sent.append(cmds[0]["line"])
            return {"ok": True}

        s.emit, s.request = emit, request
        try:
            click = "click 1 1\n"
            brain = s.brain(model=FakeProvider(script=[click, click, click + rest]))
            result = await brain.run("select the button")
            assert result.status == ("done" if rest else "stuck")
            assert sent == ["click 1 1", "click 1 1", *rest.splitlines()]
            assert [cmd_id for cmd_id, _ in finished] == started
            assert finished[2][1] == "block"
            assert not brain.killswitch.stopped
        finally:
            await s.close()

    asyncio.run(run())


def test_going_back_and_forth_gets_a_warning_then_ends_as_stuck():
    """Open a page, back out, open it again: the screen moves every turn, so
    the repeat guard never fires. The cycle guard warns after three rounds
    and ends the run two rounds after that."""
    brain, provider, backend, _ = _live(["press enter\n", "press escape\n"] * 10, max_turns=20)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("turn off auto-rotate"))
    assert result.status == "stuck" and result.turns == 10
    assert "same 2 steps" in result.error and "press enter" in result.error
    warned = [i for i, c in enumerate(provider.calls) if "gone round the same 2 steps" in c["messages"][1].content]
    assert warned and warned[0] == 6


def test_a_cycle_with_typing_keeps_the_text_out_of_the_error():
    brain, _, _, _ = _live(['type "secret words"\n', "press escape\n", "press enter\n"] * 6, max_turns=30)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("search"))
    assert result.status == "stuck" and "same 3 steps" in result.error
    assert "secret words" not in result.error and "type [redacted]" in result.error


def test_steps_that_move_on_are_not_a_cycle():
    pages = [f"click {x} 10\n" for x in range(1, 9)] + ['done "finished"\n']
    brain, _, _, _ = _live(pages, max_turns=12)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("finish the setup wizard"))
    assert result.status != "stuck"


def test_a_text_tool_call_runs_as_its_command_line():
    """Sonnet 5.5 sometimes writes a tool call as text in place of a command
    line (clients/android/TICKETS.md #19); the reply stops at its end and the
    block runs as the line it spells, with no telling off."""
    brain, provider, backend, _ = _live(
        [
            'It may open a page, so I\'ll tap it.\n<invoke name="click">\n<parameter name="x">1</parameter>\n'
            '<parameter name="y">1</parameter>\n</invoke>\nclick 2 2\n',
            'done "finished"\n',
        ],
        max_turns=3,
    )
    _screen_moves_after_each_action(brain)
    asyncio.run(brain.run("finish"))
    assert _clicks(backend) == 1 and brain.usage["pseudo_tool"] == 1
    feedback = provider.calls[1]["messages"][1].content
    assert "no tools here" not in feedback and "no valid command lines" not in feedback


def test_an_unreadable_text_tool_call_is_told_why():
    brain, provider, _, _ = _live(['<invoke name="scroll">\n</invoke>\n', 'done "finished"\n'], max_turns=3)
    _screen_moves_after_each_action(brain)
    asyncio.run(brain.run("finish"))
    assert brain.usage["pseudo_tool"] == 1
    feedback = provider.calls[1]["messages"][1].content
    assert "no tools here" in feedback and "no valid command lines" not in feedback


def test_a_loop_with_noise_in_it_still_ends():
    """A stray scroll breaks the cycle each time it is warned about; the
    third cycle in one task ends it."""
    loop = ["press enter\n", "press escape\n"] * 3 + ["scroll 1 1 0 100\n"]
    brain, provider, _, _ = _live(loop * 6, max_turns=60)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("turn off auto-rotate"))
    assert result.status == "stuck" and "warned 2 times" in result.error
    assert result.turns == 20


def test_a_loop_through_waits_is_still_a_loop():
    """A wait between the same two steps does not make them new steps."""
    loop = ["press enter\nwait 800\n", "press escape\n", "press enter\n", "press escape\nwait 500\n"] * 4
    brain, provider, _, _ = _live(loop, max_turns=40)
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("turn off auto-rotate"))
    assert result.status == "stuck" and result.turns == 10


def test_a_stuck_run_ends_with_a_closing_report():
    """The stop message alone told the user nothing: one more model call,
    with no actions, says what could not be done."""
    from freefall.server.session import failure_message

    brain, provider, backend, _ = _live(
        ["press enter\n", "press escape\n"] * 10 + ["I couldn't find a switch.\n"], max_turns=60
    )
    _screen_moves_after_each_action(brain)
    result = asyncio.run(brain.run("turn off auto-rotate"))
    assert result.status == "stuck" and result.closing_report
    assert provider.calls[-1]["messages"][0].content.startswith("You were operating")
    assert result.summary == "press enter" or result.summary  # the fake replays its last script
    assert result.summary in failure_message(result)


class _Table:
    """An element table as _after_repeat reads it."""

    def __init__(self, *lines):
        self._lines = list(lines)

    def lines(self, space="pixels"):
        return self._lines


def test_back_and_forth_between_two_screens_ends_stuck_whatever_the_steps():
    """On a page with no switch the model went back and forth for 30 to 60
    turns with a different stray step each round; the action cycle guard
    kept starting over. The screens it acted on tell."""
    from freefall.brain.loop import RunResult

    brain, _, _, _ = _live(['done "x"\n'])
    display = [_Table('#1 button "Navigate up" @39,112', '#8 button "Auto-rotate screen" @288,1192')]
    display.append(_Table('#1 button "Navigate up" @26,112', '#8 button "Auto-rotate screen" @275,1192'))  # mid-slide
    page = _Table('#1 button "Navigate up" @39,112', '#2 text "Auto-rotate screen" @288,198')
    steps = [
        (display[0], ["press #8"]),
        (page, []),  # a wait on the page: no progress either
        (page, ["press escape"]),
        (display[1], ["click 288 1192"]),
        (page, ["press escape", "wait 1000"]),
        (display[0], ["press #8"]),
        (display[0], ["press #8"]),
        (page, ["press escape"]),
        (display[0], ["scroll 288 900 0 400"]),
        (display[0], ["press #8"]),
        (page, ["inspect 0 1000 576 280"]),
    ]
    result = RunResult("max_turns")
    for i, (table, acts) in enumerate(steps, 1):
        brain.table, brain._turn_actions, brain._repeat_blocked = table, list(acts), []
        stuck = brain._after_repeat(None, result)
        warned = any("stayed on the same 2 screens" in f for f in brain.feedback)
        assert warned == (i >= 6), i
        assert stuck == (i == 10), i
        if stuck:
            break
    assert result.status == "stuck" and "same 2 screens" in result.error


def test_new_screens_are_progress():
    from freefall.brain.loop import RunResult

    brain, _, _, _ = _live(['done "x"\n'])
    result = RunResult("max_turns")
    for i in range(12):
        brain.table, brain._turn_actions, brain._repeat_blocked = _Table(f'#1 switch "Row {i}" @1,1'), ["press #1"], []
        assert not brain._after_repeat(None, result)
    assert not any("stayed on the same" in f for f in brain.feedback)


def _display(extra=0, shift=0):
    """The Display page as rows slide: a few rows more or fewer, ids and positions shifted."""
    rows = [f'button "Row {i}"' for i in range(20 + extra)] + ['button "Auto-rotate screen"']
    return _Table(*(f"#{n + 1 + shift} {r} @{39 - shift},{100 + 50 * n}" for n, r in enumerate(rows)))


def test_a_page_that_drifts_while_it_slides_is_still_one_screen():
    """rotate-cant ran 26 turns: the Display page's table had 22 to 26 rows
    from frame to frame, so exact tables saw a new screen almost every turn."""
    from freefall.brain.loop import RunResult

    brain, _, _, _ = _live(['done "x"\n'])
    page = _Table('#1 button "Navigate up" @39,112', '#2 text "Auto-rotate screen" @288,198')
    result = RunResult("max_turns")
    stuck_at = None
    for i in range(1, 15):
        table = _display(extra=i % 4, shift=i % 3) if i % 2 else page
        acts = [f"press #{21 + i % 3}" if i % 2 else ["press escape", "scroll 288 900 0 400", "click 20 20"][i % 3]]
        brain.table, brain._turn_actions, brain._repeat_blocked = table, acts, []
        if brain._after_repeat(None, result):
            stuck_at = i
            break
    assert stuck_at == 10 and "same 2 screens" in result.error


def test_turning_switches_on_one_page_is_progress():
    """Eight switches turned off on one page: the same screen every turn, but
    each turn changed a value on it."""
    from freefall.brain.loop import RunResult

    brain, _, _, _ = _live(['done "x"\n'])
    result = RunResult("max_turns")
    for i in range(12):
        rows = [f'#{n + 1} checkbox "App {n}" = "{"off" if n < i else "on"}" @1,{n}' for n in range(10)]
        brain.table, brain._turn_actions, brain._repeat_blocked = _Table(*rows), [f"press #{i + 1}"], []
        assert not brain._after_repeat(None, result), i
    assert not any("stayed on the same" in f for f in brain.feedback)


def test_the_command_after_an_empty_text_tool_call_runs():
    """An empty block, then the command on a plain line: the reply used to
    stop at `</invoke>`, before the command (clients/android/TICKETS.md #21)."""
    brain, provider, backend, _ = _live(
        ['I\'ll tap it.\n\n<invoke name="click">\n</invoke>\n\nclick 1 1\n', 'done "finished"\n'], max_turns=3
    )
    _screen_moves_after_each_action(brain)
    asyncio.run(brain.run("finish"))
    assert _clicks(backend) == 1 and brain.usage["pseudo_tool"] == 1
    assert "no tools here" not in provider.calls[1]["messages"][1].content


def test_turns_without_a_command_do_not_count_as_the_same_screen():
    from freefall.brain.loop import MAX_EMPTY_TURNS, RunResult

    brain, _, _, _ = _live(['done "x"\n'])
    page = _Table('#1 button "Navigate up" @39,112')
    result = RunResult("max_turns")

    def turn(empty):
        brain.table, brain._turn_actions, brain._repeat_blocked = page, [] if empty else ["wait 500"], []
        brain._empty_turn = empty
        return brain._after_repeat(None, result)

    for empty in (True, True, True, True, False, True, True, True, True):
        assert not turn(empty)
    assert not any("stayed on the same" in f for f in brain.feedback)
    assert MAX_EMPTY_TURNS == 5 and turn(True)
    assert result.status == "stuck" and "no command that could run" in result.error


def test_replies_with_no_commands_end_the_task():
    brain, provider, _, _ = _live(["Let me look at this screen.\n"], max_turns=60)
    result = asyncio.run(brain.run("open settings"))
    assert result.status == "stuck" and result.turns == 5 and _planner_calls(provider) == 5


@pytest.mark.parametrize("age, waits", [(60.0, True), (0.5, False)])
def test_a_task_on_an_idle_phone_waits_for_a_new_frame(age, waits):
    """The phone sends no frames while it has nothing to do: the first turn
    must not be planned on the screen from before."""
    from dataclasses import replace

    brain, _, _, _ = _live(['done "x"\n'])
    brain.cfg = replace(brain.cfg, platform="android")
    asked = []
    wait_for = brain.ring.wait_for

    async def watched(predicate, timeout, poll=None):
        asked.append(timeout)
        return await wait_for(predicate, 0, poll)

    brain.ring.wait_for = watched
    old = brain.ring.newest()
    now = brain.clock.now()
    brain.ring.push(Frame(old.jpeg, old.width, old.height, now - age))
    asyncio.run(brain.run("look"))
    assert (5.0 in asked) == waits


@pytest.mark.parametrize("same, stuck_at", [(True, 10), (False, None)])
def test_a_new_question_starts_the_screen_loop_guard_over(same, stuck_at):
    """ "Ask me before each change": each question is the next step, on the same page."""
    from freefall.brain.loop import RunResult
    from freefall.commands import parse_line
    from freefall.clock import ActionTiming

    brain, _, _, _ = _live(['done "x"\n'])
    result = RunResult("max_turns")
    stuck = None
    for i in range(20):
        acts = [f"click 1 {i}"]
        if i % 5 == 0:
            acts = []
            cmd = parse_line('ask "Go on?"' if same else f'ask "Change setting {i}?"')
            asyncio.run(brain._ask_user(cmd, ActionTiming(turn=i, index=1, command=cmd.raw)))
        brain.table, brain._turn_actions, brain._repeat_blocked = _Table('#1 button "Page" @1,1'), acts, []
        if brain._after_repeat(None, result):
            stuck = i + 1
            break
    assert stuck == stuck_at


def test_typing_the_same_text_a_third_time_gets_one_hint():
    """Instacart, 2026-12-28: it searched, went back and searched again, five times."""
    scripts = [f'type "bouillon"\nclick {i * 90 + 10} 20\n' for i in range(5)] + ['done "found it"\n']
    brain, provider, _, _ = _live(scripts, max_turns=8)
    _screen_moves_after_each_action(brain)
    asyncio.run(brain.run("find bouillon"))
    told = ["typed the same text 3 times" in c["messages"][1].content for c in provider.calls[:5]]
    assert told == [False, False, False, True, False]
