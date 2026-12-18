"""The "irreversible" approval policy (clients/android/TICKETS.md #7): typing
one line, and Return or Space on an ordinary target, never ask; sends,
purchases, deletes and sign-ins still do."""

import asyncio

import pytest

from freefall.commands import parse_line
from freefall.safety.gate import SafetyGate

TASK = "Task: Turn off Show passwords\nRecent: "
SEARCH = {"role": "field", "title": "Search settings"}
SEND = {"role": "button", "title": "Send"}


def verdict(line, policy, context=TASK, targets=(), under=""):
    gate = SafetyGate(None, platform="android", policy=policy)
    return asyncio.run(gate.assess(parse_line(line), None, context, under=under, targets=list(targets)))


@pytest.mark.parametrize("line", ['type "Show passwords"', "press enter"])
def test_the_risk_policy_reads_the_task_and_asks(line):
    assert verdict(line, "risk").action == "confirm"


def test_typing_one_line_never_asks():
    v = verdict('type "Show passwords"', "irreversible")
    assert v.action == "allow" and "irreversible" in v.reason


def test_typing_two_lines_is_still_checked():
    assert verdict('type "pay me\\nnow"', "irreversible").action == "confirm"


def test_return_on_a_known_ordinary_field_does_not_ask():
    assert verdict("press enter", "irreversible", targets=[SEARCH]).action == "allow"


def test_return_on_a_send_button_asks():
    v = verdict("press enter", "irreversible", context="Task: tell Bob hi\nRecent: ", targets=[SEND])
    assert v.action == "confirm"


def test_return_with_unknown_focus_asks_only_in_a_risky_task():
    assert verdict("press enter", "irreversible").action == "confirm"  # "passwords"
    assert verdict("press enter", "irreversible", context="Task: find toilet paper\nRecent: ").action == "allow"


def test_a_click_is_checked_as_before():
    assert verdict("click 10 10", "irreversible", under='button "Buy now"').action == "confirm"
