"""How tasks end and how many steps they take, across run records
(`freefall runs-stats`): how often runs hit the step limit (max_turns) or
the time limit (max_seconds), and what limits finished tasks actually
needed, to choose sensible defaults."""

from __future__ import annotations

import math
from collections import Counter
from pathlib import Path
from typing import Any, Iterable

from .telemetry import RunRecordError, iter_run

LIMITS = {"max_turns": "out of steps (max_turns)", "timeout": "out of time (max_seconds)"}
FINISHED = {"done", "asked"}


def run_files(paths: Iterable[str | Path]) -> list[Path]:
    files: list[Path] = []
    for p in map(Path, paths):
        files += sorted(f for f in p.rglob("*.jsonl") if f.is_file()) if p.is_dir() else [p]
    return files


def collect(paths: Iterable[str | Path]) -> list[dict[str, Any]]:
    """Every run's end (`run_done`), oldest file first. Unreadable records are skipped."""
    runs = []
    for f in run_files(paths):
        try:
            runs += [r for r in iter_run(f) if r.get("type") == "run_done"]
        except (OSError, RunRecordError):
            continue
    return runs


def percentile(values: list[float], p: float) -> float:
    """Nearest rank: the smallest value with at least p% of values at or below it."""
    ordered = sorted(values)
    return ordered[max(0, math.ceil(p / 100 * len(ordered)) - 1)]


def summarize(runs: list[dict[str, Any]]) -> str:
    if not runs:
        return "No finished runs in these records yet."
    n = len(runs)
    statuses = Counter(str(r.get("status")) for r in runs)
    lines = [f"Runs: {n}"]
    for status, label in LIMITS.items():
        hit = statuses.get(status, 0)
        lines.append(f"Hit {label}: {hit} ({hit / n:.0%})")
    lines.append("How runs ended: " + ", ".join(f"{s} {c}" for s, c in statuses.most_common()))
    limits = sorted({r["max_turns"] for r in runs if isinstance(r.get("max_turns"), int)})
    if limits:
        lines.append("Step limits in these runs: " + ", ".join(map(str, limits)))
    finished = [r for r in runs if r.get("status") in FINISHED and isinstance(r.get("turns"), int)]
    if finished:
        steps = [r["turns"] for r in finished]
        lines.append(
            f"Steps a finished task took: median {percentile(steps, 50):g}, 90% within {percentile(steps, 90):g}, "
            f"95% within {percentile(steps, 95):g}, most {max(steps)}"
        )
        times = [r["elapsed_s"] for r in finished if isinstance(r.get("elapsed_s"), (int, float))]
        if times:
            lines.append(
                f"Time a finished task took (not counting waits for you): median {percentile(times, 50):g} s, "
                f"95% within {percentile(times, 95):g} s, most {max(times):g} s"
            )
    else:
        lines.append("No finished tasks yet, so no step counts to go on.")
    return "\n".join(lines)
