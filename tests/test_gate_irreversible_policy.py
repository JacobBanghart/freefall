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


# From the Instacart run of 2026-12-28 (clients/android/TICKETS.md #22).
ORDER = (
    "Task: Go to Instacart, order me Better Than Bouillon Beef\n"
    'Recent: note "Plan: 1) open Instacart 2) open cart and checkout/place order" (ok)'
)
DEAL = {"role": "button", "title": "$5.42 · Buy 3 Save $1 · Better Than Bouillon Roasted Beef Base"}
ORDER_BUTTON = {"role": "button", "title": "Place order"}


def test_opening_an_app_never_asks_but_a_link_is_checked():
    assert verdict('open "Instacart"', "irreversible", context=ORDER).action == "allow"
    assert verdict('open "https://example.com/pay"', "irreversible", context=ORDER).action == "confirm"
    assert verdict('open "Instacart"', "risk", context=ORDER).action == "confirm"  # only this policy


def test_a_deal_badge_is_not_a_purchase_and_the_order_button_still_asks():
    assert verdict("click 124 370", "irreversible", context=ORDER, targets=[DEAL]).action == "allow"
    v = verdict("click 286 1195", "irreversible", context=ORDER, targets=[ORDER_BUTTON])
    assert v.action == "confirm" and v.target == 'button "Place order"'  # the card says what is under the tap
    # Nothing known under the tap in a task that orders: still asks.
    assert verdict("click 286 1195", "irreversible", context=ORDER).action == "confirm"


@pytest.mark.parametrize(
    ("name", "asks"),
    [
        ("Buy 1, get 1 · Five Guys", False),
        ("Buy one get one free", False),
        ("Buy any 3 save $2", False),
        ("Buy now", True),
        ("Buy 3", True),
        ("Buy 3 for $10", True),
        ("Buy 3 Save $1 · Buy now", True),
    ],
)
def test_deal_words(name, asks):
    from freefall.decide.local import risky

    assert risky(name) is asks


@pytest.mark.parametrize(
    ("name", "asks"),
    [
        ("Go to checkout, Checkout with cart total of $10.84", False),
        ("Proceed to checkout", False),
        ("Checkout", True),
        ("Go to checkout and pay", True),
        ("Go to checkout · Place order", True),
        ("Place order", True),
    ],
)
def test_going_to_the_checkout_runs_and_ordering_asks(name, asks):
    button = {"role": "button", "title": name}
    v = verdict("click 286 1195", "irreversible", context=ORDER, targets=[button])
    assert (v.action == "confirm") is asks
    assert verdict("click 286 1195", "risk", context=ORDER, targets=[button]).action == "confirm"
