import asyncio
from types import SimpleNamespace

from freefall.capture import ring as ring_module
from freefall.types import Frame


def fake_clock(monkeypatch, ring, changes_at):
    """Sleeps advance a fake clock; a changed frame arrives at each time in changes_at."""
    now = 0.0
    pending = sorted(changes_at)

    async def sleep(seconds):
        nonlocal now
        now += seconds
        while pending and pending[0] <= now:
            ring.push(Frame(b"", 1, 1, pending.pop(0), changed=True))

    loop = SimpleNamespace(time=lambda: now)
    monkeypatch.setattr(ring_module, "asyncio", SimpleNamespace(get_running_loop=lambda: loop, sleep=sleep))
    return lambda: now


def test_quiet_screen_returns_after_one_quiet_window(monkeypatch):
    ring = ring_module.FrameRing()
    clock = fake_clock(monkeypatch, ring, [])
    assert asyncio.run(ring.wait_quiet(0.3, 2.0)) is True
    assert clock() == 0.3


def test_waits_while_the_app_is_still_building(monkeypatch):
    ring = ring_module.FrameRing()
    clock = fake_clock(monkeypatch, ring, [0.2, 0.5, 0.7])
    assert asyncio.run(ring.wait_quiet(0.3, 2.0)) is True
    assert abs(clock() - 1.2) < 1e-9


def test_a_screen_that_never_settles_gives_up_at_the_cap(monkeypatch):
    ring = ring_module.FrameRing()
    clock = fake_clock(monkeypatch, ring, [i / 10 for i in range(1, 40)])
    assert asyncio.run(ring.wait_quiet(0.3, 2.0)) is False
    assert abs(clock() - 2.0) < 1e-9
