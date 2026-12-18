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


def test_runs_are_compared_by_config_with_cost(tmp_path):
    base = {"provider": "anthropic:claude-sonnet-5-5", "effort": "", "max_tokens": 600, "prompt_id": "abcd1234"}
    _write(
        tmp_path / "a.jsonl",
        {
            **base,
            "status": "done",
            "turns": 4,
            "elapsed_s": 20.0,
            "usage": {
                "input": 1_000_000,
                "output": 100_000,
                "cache_read": 0,
                "cache_write": 0,
                "cut_off": 1,
                "pseudo_tool": 2,
            },
        },
        {
            **base,
            "max_tokens": 4000,
            "status": "done",
            "turns": 3,
            "usage": {"input": 0, "output": 0, "cache_read": 1_000_000, "cache_write": 0},
        },
        {"status": "done", "turns": 2},
    )
    text = summarize(collect([tmp_path]))
    assert "anthropic:claude-sonnet-5-5 effort=default max_tokens=600 prompt=abcd1234: 1 runs, finished 100%" in text
    assert "1 replies cut off at max_tokens" in text and "2 replies stopped at a text tool call" in text
    assert "median $3.000 a run" in text  # 1M input at $2 + 100k output at $10
    assert "max_tokens=4000" in text and "100% of input from cache" in text and "median $0.100 a run" in text
    assert "  unrecorded: 1 runs" in text
