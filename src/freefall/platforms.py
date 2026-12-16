"""The client's OS, from `platform` in session.create: macos, windows, linux, android.

It decides which keyboard the planner writes for (ctrl shortcuts on Windows
and Linux, where `cmd` is the Windows or Super key), which key combos the
safety gate treats as deleting or as plain navigation, and which shell text
it denies. Android is a phone: the planner writes taps and swipes, Back and
Home (platforms.py has no keyboard for it). A client that names no platform
gets the brain's own OS.
"""

from __future__ import annotations

import sys

PLATFORMS = ("macos", "windows", "linux", "android")
PLATFORM_NAMES = {"macos": "macOS", "windows": "Windows", "linux": "Linux", "android": "Android"}


def local_platform() -> str:
    """The brain's own OS: Windows when it runs there, else macOS."""
    return "windows" if sys.platform == "win32" else "macos"


def resolve_platform(platform: str | None) -> str:
    if platform is None:
        return local_platform()
    if platform not in PLATFORMS:
        raise ValueError(f"unknown platform {platform!r}")
    return platform
