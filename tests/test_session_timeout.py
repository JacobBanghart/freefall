from freefall.server.session import TIMEOUT_MESSAGE
import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock

from freefall.config import Config
from freefall.server.session import Session


def test_session_timeout_reports_a_stopped_task_with_a_timeout_reason():
    async def run():
        session = Session(Config(max_seconds=0))
        session.emit = AsyncMock()
        task = session.tasks.add("offline test", activate=True)
        session.current = task.id

        async def wait_for_model(_):
            await asyncio.Event().wait()

        try:
            await session.plan(SimpleNamespace(run=wait_for_model), task)
            session.emit.assert_any_await("error", code="timeout", message=TIMEOUT_MESSAGE)
            assert session.describe(session.tasks.get(task.id))["state"] == "stopped"
            assert session.tasks.notes(task.id) == [TIMEOUT_MESSAGE]
            assert session.current is None
            assert session.status == "Listening"
        finally:
            await session.close()

    asyncio.run(run())


def test_a_stopped_run_still_logs_its_end():
    """A user's Stop or a dropped client cancels the run mid-turn; runs-stats still counts it."""

    async def run():
        session = Session(Config(max_seconds=60))
        session.emit = AsyncMock()
        events = []
        session.telemetry = SimpleNamespace(event=lambda kind, **kw: events.append((kind, kw)), close=lambda: None)
        task = session.tasks.add("offline test", activate=True)
        session.current = task.id

        async def wait_for_model(_):
            await asyncio.Event().wait()

        job = asyncio.create_task(session.plan(SimpleNamespace(run=wait_for_model), task))
        await asyncio.sleep(0.05)
        job.cancel()
        try:
            await job
        except asyncio.CancelledError:
            pass
        done = [kw for kind, kw in events if kind == "run_done"]
        assert len(done) == 1 and done[0]["status"] == "cancelled"
        session.telemetry = None
        await session.close()

    asyncio.run(run())


def test_a_run_that_ends_before_its_first_turn_logs_its_end():
    from freefall.brain.loop import RunResult

    async def run():
        session = Session(Config(max_seconds=60))
        session.emit = AsyncMock()
        events = []
        session.telemetry = SimpleNamespace(event=lambda kind, **kw: events.append((kind, kw)), close=lambda: None)
        task = session.tasks.add("offline test", activate=True)
        session.current = task.id

        async def no_frames(_):
            return RunResult(
                "error", error="no frames: no app Freefall may use is in front on the phone (is it locked?)"
            )

        b = SimpleNamespace(run=no_frames, run_logged=False, cfg=SimpleNamespace(guide=False), said=[])
        await session.plan(b, task)
        done = [kw for kind, kw in events if kind == "run_done"]
        assert len(done) == 1 and done[0]["status"] == "error" and "no frames" in done[0]["summary"]
        session.telemetry = None
        await session.close()

    asyncio.run(run())


def test_the_goal_prompt_setting_reaches_the_planner():
    session = Session(Config(android_prompt="goal"))
    assert session.brain(planning=True).cfg.android_prompt == "goal"
