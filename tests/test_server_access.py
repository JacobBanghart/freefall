"""Sessions off loopback need a token and a Tailscale address (server/access.py)."""

import asyncio
import json
import os
import stat
import sys
from contextlib import asynccontextmanager
from pathlib import Path

import pytest

from ws_test_server import socket_dir

from freefall import cli
from freefall.config import Config
from freefall.server.access import authorized, check_host, load_token

TOKEN = "t" * 43


def test_loopback_is_open_and_only_a_tailnet_address_may_be_shared():
    for host in ("127.0.0.1", "::1", "localhost"):
        check_host(host, None)
    check_host("100.64.0.1", TOKEN)
    check_host("fd7a:115c:a1e0::5", TOKEN)
    with pytest.raises(ValueError, match="needs a session token"):
        check_host("100.101.102.103", None)
    for host in ("0.0.0.0", "::", "192.168.1.20", "10.0.0.2", "8.8.8.8", "100.128.0.1"):
        with pytest.raises(ValueError, match="Tailscale address"):
            check_host(host, TOKEN)
    with pytest.raises(ValueError, match="give an IP address"):
        check_host("devbox.example", TOKEN)


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX file modes")
def test_the_token_file_is_made_private_and_reused(tmp_path):
    path = tmp_path / "session-token"
    token, made = load_token(path)
    assert made and len(token) >= 32
    assert stat.S_IMODE(path.stat().st_mode) == 0o600
    assert load_token(path) == (token, False)
    os.chmod(path, 0o644)
    with pytest.raises(PermissionError):
        load_token(path)
    os.chmod(path, 0o600)
    path.write_text("short\n")
    with pytest.raises(ValueError):
        load_token(path)


def test_bearer_header():
    assert authorized(f"Bearer {TOKEN}", TOKEN)
    assert authorized(f"bearer {TOKEN}", TOKEN)
    for header in (None, "", TOKEN, f"Basic {TOKEN}", f"Bearer {TOKEN}x", "Bearer "):
        assert not authorized(header, TOKEN), header


def test_cli_refuses_an_open_network_address(tmp_path, capsys):
    args = cli.build_parser().parse_args(["serve", "--host", "0.0.0.0"])
    assert args.func(args) == 2
    assert "Tailscale address" in capsys.readouterr().err
    args = cli.build_parser().parse_args(["serve", "--host", "100.64.0.1"])
    assert args.func(args) == 2
    assert "--token-file" in capsys.readouterr().err


def test_a_session_without_the_token_gets_401(monkeypatch):
    from websockets.asyncio.client import connect
    from websockets.asyncio.server import serve as listen
    from websockets.exceptions import InvalidStatus

    from freefall import server

    async def run(directory):
        ready = asyncio.get_running_loop().create_future()

        @asynccontextmanager
        async def capture_port(*args, **kwargs):
            async with listen(*args, **kwargs) as listener:
                ready.set_result(listener.sockets[0].getsockname()[1])
                yield listener

        monkeypatch.setattr(server, "listen", capture_port)
        monkeypatch.setattr(server, "socket_path", lambda port: Path(directory) / "test.sock")
        task = asyncio.create_task(server.serve("127.0.0.1", 0, Config(), TOKEN))
        try:
            uri = f"ws://127.0.0.1:{await asyncio.wait_for(ready, 5)}/v1/session"
            for headers in (None, {"Authorization": "Bearer wrong"}):
                with pytest.raises(InvalidStatus) as error:
                    await connect(uri, proxy=None, additional_headers=headers)
                assert error.value.response.status_code == 401
            async with connect(uri, proxy=None, additional_headers={"Authorization": f"Bearer {TOKEN}"}) as ws:
                create = {"platform": "android", "mode": "dry-run", "client": "freefall-test/0.1"}
                await ws.send(json.dumps({"type": "session.create", "id": "e1", "ts": 0, "data": create}))
                assert json.loads(await ws.recv())["type"] == "session.created"
        finally:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)

    with socket_dir() as directory:
        asyncio.run(run(directory))
