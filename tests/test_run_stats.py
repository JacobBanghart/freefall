"""`freefall runs-stats`: how often runs hit their limits, and what finished tasks needed."""

import json

from freefall.cli import main
from freefall.run_stats import collect, percentile, summarize


def _write(path, *runs):
    path.write_text("".join(json.dumps({"t": 1.0, "type": "run_done", **r}) + "\n" for r in runs))


def test_it_counts_limit_hits_and_the_steps_finished_tasks_took(tmp_path):
    (tmp_path / "phone").mkdir()
    _write(
        tmp_path / "a.jsonl",
        {"status": "done", "turns": 4, "max_turns": 100, "elapsed_s": 30.0},
        {"status": "max_turns", "turns": 100, "max_turns": 100},
    )
    _write(
        tmp_path / "phone" / "b.jsonl",
        {"status": "asked", "turns": 12, "max_turns": 10},
        {"status": "timeout", "turns": 7},
    )
    (tmp_path / "c.jsonl").write_text('{"t": 1, "type": "turn"}\n')
    text = summarize(collect([tmp_path]))
    assert "Runs: 4" in text
    assert "Hit out of steps (max_turns): 1 (25%)" in text
    assert "Hit out of time (max_seconds): 1 (25%)" in text
    assert "Step limits in these runs: 10, 100" in text
    assert "median 4, 90% within 12, 95% within 12, most 12" in text


def test_no_runs_says_so():
    assert summarize([]) == "No finished runs in these records yet."
    assert percentile([1, 2, 3, 4], 50) == 2


def test_the_command_prints_the_summary(tmp_path, capsys):
    _write(tmp_path / "a.jsonl", {"status": "done", "turns": 3})
    assert main(["runs-stats", str(tmp_path)]) == 0
    assert "Runs: 1" in capsys.readouterr().out
