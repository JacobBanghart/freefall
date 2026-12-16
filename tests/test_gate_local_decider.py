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
