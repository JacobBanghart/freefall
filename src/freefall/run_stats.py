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
# Dollars per million tokens: input, output, cache read, cache write. Only
# models listed here get a cost; others show tokens alone.
PRICES = {
    "anthropic:claude-sonnet-5-5": (2.0, 10.0, 0.10, 2.50),
    "anthropic:claude-opus-5-5": (4.0, 20.0, 0.20, 5.00),
    "anthropic:claude-haiku-5-5": (0.10, 0.50, 0.01, 0.125),
}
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


def config_of(run: dict[str, Any]) -> str:
    """The settings a run used, as one label ("unrecorded" for older runs)."""
    if not run.get("provider"):
        return "unrecorded"
    effort = run.get("effort") or "default"
    return f"{run['provider']} effort={effort} max_tokens={run.get('max_tokens')} prompt={run.get('prompt_id') or '?'}"


def cost(run: dict[str, Any]) -> float | None:
    """The run's model cost in dollars, when its model's prices are known."""
    price = PRICES.get(str(run.get("provider")))
    usage = run.get("usage")
    if price is None or not isinstance(usage, dict):
        return None
    keys = ("input", "output", "cache_read", "cache_write")
    return sum((usage.get(k) or 0) * p for k, p in zip(keys, price)) / 1e6


def by_config(runs: list[dict[str, Any]]) -> list[str]:
    """One line per config: how its runs went, to compare settings."""
    groups: dict[str, list[dict[str, Any]]] = {}
    for r in runs:
        groups.setdefault(config_of(r), []).append(r)
    lines = []
    for label, rs in sorted(groups.items(), key=lambda kv: -len(kv[1])):
        n = len(rs)
        finished = [r for r in rs if r.get("status") in FINISHED]
        hits = sum(r.get("status") in LIMITS for r in rs)
        parts = [f"{n} runs", f"finished {len(finished) / n:.0%}", f"hit a limit {hits}"]
        steps = [r["turns"] for r in finished if isinstance(r.get("turns"), int)]
        if steps:
            parts.append(f"median {percentile(steps, 50):g} steps")
        times = [r["elapsed_s"] for r in finished if isinstance(r.get("elapsed_s"), (int, float))]
        if times:
            parts.append(f"median {percentile(times, 50):g} s")
        usage = [r["usage"] for r in rs if isinstance(r.get("usage"), dict)]
        if usage:
            parts.append(f"median {percentile([u.get('output') or 0 for u in usage], 50):g} output tokens")
            reads = sum(u.get("cache_read") or 0 for u in usage)
            total_in = reads + sum(u.get("input") or 0 for u in usage)
            if total_in:
                parts.append(f"{reads / total_in:.0%} of input from cache")
            cut = sum(u.get("cut_off") or 0 for u in usage)
            if cut:
                parts.append(f"{cut} replies cut off at max_tokens")
            pseudo = sum(u.get("pseudo_tool") or 0 for u in usage)
            if pseudo:
                parts.append(f"{pseudo} replies stopped at a text tool call")
        costs = [c for c in map(cost, rs) if c is not None]
        if costs:
            parts.append(f"median ${percentile(costs, 50):.3f} a run")
        lines.append(f"  {label}: " + ", ".join(parts))
    return lines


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
    lines.append("By config:")
    lines += by_config(runs)
    return "\n".join(lines)
