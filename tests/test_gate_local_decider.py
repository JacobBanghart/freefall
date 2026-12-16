"""`decider = "local"` scores like the offline check (SafetyGate(None)): an
element line is judged by its action and target, not by the task's words, so a
task that mentions passwords does not make every press ask (found on Android:
"open the passwords and accounts settings" asked before pressing Navigate up)."""

import asyncio

from freefall.commands import parse_line
from freefall.decide.local import LocalDecider
from freefall.elements import parse_table
from freefall.safety.gate import SafetyGate

from test_elements import payload

UP = dict(n=1, role="AXButton", title="Navigate up", x=2, y=2, w=24, h=8)
ROW = dict(n=9, role="AXButton", title="Passwords, passkeys & accounts", x=2, y=40, w=200, h=20)
TASK = "Task: open the passwords and accounts settings"


def verdict(gate, line, task=TASK):
    t = parse_table(payload(UP, ROW))
    return asyncio.run(gate.check(parse_line(line, elements=t), None, task))


def test_local_decider_judges_element_lines_by_their_target():
    for gate in (SafetyGate(LocalDecider(), platform="android"), SafetyGate(None, platform="android")):
        assert verdict(gate, "press #1").action == "allow"
        # The row's own name is risky: the floor asks whatever the score.
        assert verdict(gate, "press #9").action == "confirm"
        # A pixel tap names no target, so the task still decides.
        assert verdict(gate, "click 10 10").action == "confirm"
        assert verdict(gate, "click 10 10", "Task: turn on dark theme").action == "allow"


SHOPPING = "Task: open Instacart and add the items on my list to the cart"


def test_android_typing_a_phrase_asks_nothing_but_checkout_still_asks():
    # On Android `type` sets the focused text field's text: a space in it
    # presses nothing, so "Toilet paper" in a search field needs no question.
    gate = SafetyGate(LocalDecider(), platform="android")
    assert asyncio.run(gate.check(parse_line('type "Toilet paper"'), None, SHOPPING)).action == "allow"
    # On a computer a space can press a focused button: that still asks.
    mac = SafetyGate(LocalDecider(), platform="macos")
    assert asyncio.run(mac.check(parse_line('type "Toilet paper"'), None, SHOPPING)).action == "confirm"
    for title, action in (("Add to cart", "allow"), ("Checkout", "confirm"), ("Place order", "confirm")):
        t = parse_table(payload(dict(n=1, role="AXButton", title=title, x=2, y=40, w=200, h=20)))
        assert asyncio.run(gate.check(parse_line("press #1", elements=t), None, SHOPPING)).action == action, title


def test_a_buy_it_again_badge_is_not_a_purchase_but_buy_now_still_asks():
    # Instacart's product cards read "Best seller · Buy it again · $34.49 ·
    # Charmin…": tapping one opens the product, it buys nothing.
    gate = SafetyGate(LocalDecider(), platform="android")
    for title, action in (
        ("Best seller · Buy it again · $34.49 · Charmin Ultra Soft", "allow"),
        ("Buy them again", "allow"),
        ("Buy now", "confirm"),
        ("Buy it", "confirm"),
    ):
        t = parse_table(payload(dict(n=1, role="AXButton", title=title, x=2, y=40, w=200, h=20)))
        assert asyncio.run(gate.check(parse_line("press #1", elements=t), None, SHOPPING)).action == action, title
