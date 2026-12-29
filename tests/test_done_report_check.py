"""The done check with evidence (clients/android/TICKETS.md #2): a separate
decider judges the model's report against the final screen and the actions
the task ran, so "was already on" after a tap on the switch gets another turn."""

import asyncio

from freefall.config import Config
from freefall.decide.fake import FakeDecider
from freefall.server.session import Session
from test_brain import _live, _screen_moves_after_each_action


class InTurn(FakeDecider):
    """report_true answers in order, the last one repeating."""

    def __init__(self, ps):
        super().__init__()
        self.ps = list(ps)

    async def decide(self, questions, **kw):
        self.answers = {"report_true": self.ps.pop(0) if len(self.ps) > 1 else self.ps[0]}
        return await super().decide(questions, **kw)


class Failing(FakeDecider):
    async def decide(self, questions, **kw):
        raise RuntimeError("checker down")


def test_a_report_the_checker_rejects_gets_another_turn():
    brain, provider, _, decider = _live(
        ['click 10 10\ndone "Dark theme was already on."\n', 'done "Dark theme is on now."\n'],
        decider=FakeDecider({"risk": 0, "step_done": 0.9}),
        early_done_threshold=None,
    )
    _screen_moves_after_each_action(brain)
    checker = InTurn([0.1, 0.9])
    brain.done_decider = checker
    result = asyncio.run(brain.run("turn on dark theme"))
    assert len(provider.calls) == 2
    first = checker.calls[0]
    assert first["questions"] == ["report_true"] and first["images"] == 1
    assert "Report: Dark theme was already on." in first["text"] and "click 10 10" in first["text"]
    feedback = provider.calls[1]["messages"][1].content
    assert "does not match" in feedback and "already so" in feedback
    # The screen-only step_done was not asked for these done claims.
    assert all("step_done" not in c["questions"] for c in decider.calls)
    assert result.status == "done" and result.summary == "Dark theme is on now."


def test_a_report_the_checker_accepts_is_done():
    brain, _, _, _ = _live(['click 10 10\ndone "Dark theme is on now."\n'], early_done_threshold=None)
    _screen_moves_after_each_action(brain)
    brain.done_decider = FakeDecider({"report_true": 0.95})
    result = asyncio.run(brain.run("turn on dark theme"))
    assert result.status == "done" and result.verified_p == 0.95


def test_a_failing_checker_falls_back_to_the_screen_check():
    brain, _, _, _ = _live(
        ['click 10 10\ndone "Dark theme is on now."\n'],
        decider=FakeDecider({"risk": 0, "step_done": 0.9}),
        early_done_threshold=None,
    )
    _screen_moves_after_each_action(brain)
    brain.done_decider = Failing()
    result = asyncio.run(brain.run("turn on dark theme"))
    assert result.status == "done" and result.verified_p == 0.9


def test_the_session_gives_a_planning_brain_the_done_checker():
    s = Session(Config(provider="fake", decider="fake", done_decider="fake"))
    assert s.brain(planning=True).done_decider is not None
    assert s.brain(planning=False).done_decider is None
    assert Session(Config(provider="fake", decider="fake")).brain(planning=True).done_decider is None


def test_a_report_doubted_three_times_ends_unverified_with_the_claim():
    brain, provider, _, _ = _live(['click 10 10\ndone "Dark theme is on."\n'], max_turns=20, early_done_threshold=None)
    _screen_moves_after_each_action(brain)
    brain.done_decider = FakeDecider({"report_true": 0.1})
    result = asyncio.run(brain.run("turn on dark theme"))
    assert result.status == "unverified" and result.summary == "Dark theme is on."
    assert "doubted three times" in result.error and len(provider.calls) == 3


def test_the_checker_gets_the_notes_the_task_took():
    """Prices compared on screens it has left are not made up (TICKETS.md #22)."""
    script = 'note "Walmart $5.42, Vallarta $3.99"\nclick 10 10\ndone "Vallarta is cheapest."\n'
    brain, _, _, _ = _live([script], early_done_threshold=None)
    _screen_moves_after_each_action(brain)
    checker = brain.done_decider = FakeDecider({"report_true": 0.95})
    assert asyncio.run(brain.run("order bouillon")).status == "done"
    assert "Notes it took on the way: Walmart $5.42, Vallarta $3.99" in checker.calls[0]["text"]
