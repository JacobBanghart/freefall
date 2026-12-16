# Freefall for Android (prototype)

A thin client of the Freefall brain, like the Windows and Linux clients, on the same Rust core
(`clients/core`: protocol, session, mode gate, privacy filters). The app is Rust only, built with
[ferrotwin](https://github.com/JacobBanghart/ferrotwin). Its accessibility, microphone and apps crates
supply the Android parts, so the whole client is one Rust crate that calls the core directly.

Sideload only: Google Play restricts AccessibilityService apps that aren't accessibility tools.

## What it does

| Part | Android | Desktop counterpart |
|---|---|---|
| Scope | Always bound to one app, the package you pick: Android reads and captures only that app (`set_readable`) | Private mode |
| Frames | The app's top window via `AccessibilityService.takeScreenshot(OfWindow)`, JPEG, long edge 1280 px, once a second. No MediaProjection | ScreenCaptureKit, WGC, X11, portal |
| Element table | The window's node tree, with roles mapped to the core's (`field`, `button`, `checkbox`, …). Rows with no name are named from their children's text. Password fields and everything under them are never read | AX, UIA, AT-SPI |
| Dry-run (default) | Plans every line, posts nothing | same |
| Background | `press #N`, `type #N`, `focus #N` through accessibility actions. `type "…"` sets the focused field, `press escape` is Back. Taps and swipes are refused | AX, UIA, AT-SPI actions |
| Drive | Taps, long presses (`click X Y right`), swipes (`drag`, `scroll`) as accessibility gestures. Back and Home are global actions. No other keys | posted mouse and keyboard |
| Stop (Esc twice) | The app's Stop button, the system's floating accessibility button, and the Stop on the Live notification | Esc twice |
| Confirmations | Shown in the app (Approve or Deny). The countdown denies | macOS app asks; headless clients deny |
| Live | Mic at 16 kHz, upsampled to the protocol's 24 kHz `audio_in`, plus frames. `live.start` without voice: transcripts only | macOS app |

`session.create.platform` is `android`. The brain then writes a touch prompt with the same command
lines (`src/freefall/brain/prompt.py`, `live/agent.py` `live_prompt`).

The package is the identity: Android gives an accessibility service an app's package, not its
pid. So the binding's `pid` is a hash of the package, and the frame guard trips on a frame from
another package or once the package is uninstalled.

## Build and run on an emulator

```sh
cd clients/android
mise trust && mise install                     # Rust 1.100.1 with Android targets, JDK 17, SDK, cargo-ndk
cargo install --locked --git https://github.com/JacobBanghart/ferrotwin \
  --rev 2bfe529469f3c16c7149ac1b4d5ae62316dd1a16 ferrotwin-cli
cargo test                                     # host tests: tree mapping, gestures, audio
ferrotwin build android --abis x86_64          # debug APK for the emulator
```

Use an emulator with no accounts signed in, because Live streams the app's screen and audio to the
model. Start the brain on the computer's loopback (`freefall serve`, default `127.0.0.1:8765`). Then:

```sh
scripts/emulator-run emulator-5554 config.json [request.wav]
```

The script installs the APK, turns on the accessibility service and makes the floating button
Freefall's Stop. It runs `adb reverse tcp:8765 tcp:8765`, which keeps the brain on loopback. It then
copies `config.json` to the app's `files/freefall.json` and starts the app:

```json
{"brain": "ws://127.0.0.1:8765/v1/session", "package": "com.android.settings",
 "mode": "dry-run", "request": "what's on this screen?", "autostart": true,
 "live": false, "recording": "request.wav", "provider": "gemini-live:gemini-4-live"}
```

With `"live": true` the app starts Live. With `recording`, it plays that WAV (16-bit PCM) into Live
in place of the microphone, which hears nothing on an emulator. Watch it with
`adb logcat -s ferrotwin:I | grep freefall:`.

Never `am force-stop` the app: Android turns its accessibility service off when you do.

## Not done yet

- **Remote brain:** the session socket has no auth, so the brain stays on loopback. A phone on the
  tailnet needs a token (and `wss://`) first.
- **Voice out:** Live runs without its spoken replies (`speak` off), and the app shows transcripts.
  `Client::voice` keeps the PCM, but nothing plays it yet.
- **Keys:** there's no `press enter` (ferrotwin has no IME action yet). Tap the on-screen button.
- **`open "App"`:** the core still refuses to act on it. The app opens the bound app when the
  session starts.
- **Takeover:** the user's own touches aren't observed, so they don't interrupt a batch.
- **Dialog windows:** frames show the app's top window. A dialog that isn't full screen is framed
  with the core's 8 px crop padding, so coordinates on it may be off by up to 8 px. Element lines
  aren't affected.
- **Drawing (`draw`) and routines** aren't advertised.
