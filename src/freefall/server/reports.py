"""Problem reports: when a task fails, or the user asks Live to report
something, the brain runs `report_cmd` with a short report on stdin. Pointed
at a T3 Code thread (`t3 thread send ID -`), the agent there reads the run
record, fixes Freefall and ships the fix: Freefall reports its own problems.

Reports hold the task text and the lines that ran (typed text too), so they
go only where the user's own config says; never set by ./freefall.toml.
Keys are scrubbed. Sending never blocks the session: a slow or failing
command is logged and dropped.
"""

from __future__ import annotations

import asyncio
import sys
import time
from collections import deque

from ..redact import redact

SEND_TIMEOUT_S = 30.0
MAX_REPORT_CHARS = 6_000
LINES_KEPT = 12  # the last lines of the task, with how each ended
REPEAT_WINDOW_S = 600.0  # the same failure again within this is not sent again
MAX_PER_HOUR = 12


def _log(line: str) -> None:
    print(line, file=sys.stderr, flush=True)


class Reporter:
    def __init__(self, cmd: list[str], clock=time.monotonic):
        self.cmd = [str(c) for c in cmd]
        self.clock = clock
        self.sent: deque[float] = deque()
        self.recent: dict[str, float] = {}
        self.pending: set[asyncio.Task] = set()

    def _allowed(self, key: str) -> bool:
        now = self.clock()
        while self.sent and now - self.sent[0] > 3600:
            self.sent.popleft()
        if len(self.sent) >= MAX_PER_HOUR:
            return False
        if key and now - self.recent.get(key, -1e9) < REPEAT_WINDOW_S:
            return False
        self.sent.append(now)
        if key:
            self.recent[key] = now
        return True

    def send(self, text: str, key: str = "") -> bool:
        """Queue one report; False when it was dropped (a repeat, or too many)."""
        if not self.cmd or not self._allowed(key):
            return False
        body = redact(text)[:MAX_REPORT_CHARS]
        task = asyncio.get_running_loop().create_task(self._run(body))
        self.pending.add(task)
        task.add_done_callback(self.pending.discard)
        return True

    async def _run(self, body: str) -> None:
        try:
            proc = await asyncio.create_subprocess_exec(
                *self.cmd,
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.DEVNULL,
                stderr=asyncio.subprocess.PIPE,
            )
        except OSError as exc:
            _log(f"report: could not run {self.cmd[0]}: {exc}")
            return
        try:
            async with asyncio.timeout(SEND_TIMEOUT_S):
                _, err = await proc.communicate(body.encode())
        except TimeoutError:
            proc.kill()
            await proc.wait()
            _log(f"report: {self.cmd[0]} took over {SEND_TIMEOUT_S:.0f}s; dropped")
            return
        if proc.returncode:
            tail = " ".join(redact(err.decode(errors="replace")).split())[-300:]
            _log(f"report: {self.cmd[0]} exited {proc.returncode}: {tail}")
        else:
            _log("report: sent")

    async def drain(self) -> None:
        if self.pending:
            await asyncio.gather(*self.pending, return_exceptions=True)


def describe(
    kind: str,
    *,
    task: str = "",
    outcome: str = "",
    lines: list[str] | tuple[str, ...] = (),
    asked: list[str] | tuple[str, ...] = (),
    platform: str | None = None,
    mode: str = "",
    provider: str = "",
    run_record: str = "",
    note: str = "",
) -> str:
    """The report text: what was asked, how it ended, the last lines that ran
    and where the full run record is."""
    out = [f"[Freefall report: {kind}]"]
    if note:
        out.append(f"User says: {note}")
    if task:
        out.append(f"Task: {task}")
    if outcome:
        out.append(f"Outcome: {outcome}")
    where = ", ".join(p for p in (platform or "", mode and f"{mode} mode", provider) if p)
    if where:
        out.append(f"Where: {where}")
    if lines:
        out.append("Last lines (with how each ended):")
        out.extend(f"  {line}"[:300] for line in list(lines)[-LINES_KEPT:])
    if asked:
        out.append("The user had to approve (why the gate asked):")
        out.extend(f"  {line}"[:300] for line in list(asked)[-LINES_KEPT:])
    if run_record:
        out.append(f"Run record: {run_record}")
    if platform == "android":
        out.append("Phone log: adb shell run-as dev.freefall.android cat files/freefall.log")
    return "\n".join(out)
