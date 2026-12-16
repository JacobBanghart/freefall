"""Who may open a session on `freefall serve`.

By default the brain listens on loopback and anyone on this machine may open a
session. A phone needs the brain on the network, and a session sees its screen
and microphone and sends it commands, so off loopback two things are required:

- a session token (`--token-file`): every handshake carries
  `Authorization: Bearer <token>`, or gets 401 before any session starts;
- a Tailscale address (100.64.0.0/10 or fd7a:115c:a1e0::/48). The protocol is
  plain ws://, and the tailnet's WireGuard is what encrypts it, so the brain
  never listens on Wi-Fi, a LAN or every interface (0.0.0.0).

With a token the brain asks for it on loopback too.
"""

from __future__ import annotations

import hmac
import ipaddress
import os
import secrets
import stat
from pathlib import Path

TAILNET = (ipaddress.ip_network("100.64.0.0/10"), ipaddress.ip_network("fd7a:115c:a1e0::/48"))
MIN_TOKEN = 32


def is_tailnet(ip: ipaddress.IPv4Address | ipaddress.IPv6Address) -> bool:
    return any(ip in net for net in TAILNET)


def check_host(host: str, token: str | None) -> None:
    """Raise ValueError unless sessions on `host` are allowed."""
    if host == "localhost":
        return
    try:
        ip = ipaddress.ip_address(host.strip("[]"))
    except ValueError:
        raise ValueError(f"--host {host}: give an IP address (loopback, or this machine's Tailscale address)") from None
    if ip.is_loopback:
        return
    if not is_tailnet(ip):
        raise ValueError(
            f"--host {host}: off this machine the brain listens only on a Tailscale address "
            "(100.64.0.0/10 or fd7a:115c:a1e0::/48), whose WireGuard encrypts the session; "
            "never on Wi-Fi, a LAN or 0.0.0.0"
        )
    if token is None:
        raise ValueError(f"--host {host}: a phone or another computer needs a session token: add --token-file PATH")


def load_token(path: Path) -> tuple[str, bool]:
    """The token in `path`, made (random, 0600) when the file does not exist.
    Returns (token, made). A file others can read or write is refused."""
    path = path.expanduser()
    try:
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    except FileExistsError:
        info = path.stat()
        if os.name != "nt" and (info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) & 0o077):
            raise PermissionError(f"{path} must be yours alone (chmod 600)") from None
        token = path.read_text().strip()
        if len(token) < MIN_TOKEN or not token.isascii() or any(c.isspace() for c in token):
            raise ValueError(f"{path}: a session token is one line of at least {MIN_TOKEN} characters") from None
        return token, False
    with os.fdopen(fd, "w") as fh:
        token = secrets.token_urlsafe(32)
        fh.write(token + "\n")
    return token, True


def authorized(header: str | None, token: str) -> bool:
    scheme, _, presented = (header or "").partition(" ")
    return scheme.lower() == "bearer" and hmac.compare_digest(presented.strip().encode(), token.encode())
