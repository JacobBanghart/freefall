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
| Frames | The app's top window via `AccessibilityService.takeScreenshot(OfWindow)`, JPEG, long edge 1280 px, once a second while a task runs, Live is on or a question is open (and 10 s around them); otherwise the screen stays on the phone. No MediaProjection | ScreenCaptureKit, WGC, X11, portal |
| Element table | The window's node tree, with roles mapped to the core's (`field`, `button`, `checkbox`, …). Rows with no name are named from their children's text. Password fields and everything under them are never read | AX, UIA, AT-SPI |
| Dry-run (default) | Plans every line, posts nothing | same |
| Background | `press #N`, `type #N`, `focus #N` through accessibility actions. `type "…"` sets the focused field, `press escape` is Back, and `scroll` makes the list under the point scroll itself. Taps and drags are refused | AX, UIA, AT-SPI actions |
| Drive | Taps, long presses (`click X Y right`), swipes (`drag`, `scroll`) as accessibility gestures. Back and Home are global actions. No other keys | posted mouse and keyboard |
| Stop (Esc twice) | The app's Stop button, the system's floating accessibility button, and the Stop on the Live notification | Esc twice |
| Confirmations | A card over the app at work, with Live on too, names the line and what it lands on, with Approve and Deny; the app stays in front and the session keeps running meanwhile (`ConfirmPolicy::Ask`). The countdown, or Stop, denies | macOS app asks; headless clients deny |
| Live | Mic at 16 kHz (the call source, with echo cancelling), upsampled to the protocol's 24 kHz `audio_in`, plus frames. Replies play aloud (`voice_out` through AAudio, routed like a call so the echo canceller hears them) and show as text. Speaking over a reply cuts it at once. `"speak": false` keeps it text only | macOS app |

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
  --rev e9dc96cfc943604bf0dc910bf25c2408a563757a ferrotwin-cli
cargo test                                     # host tests: tree mapping, gestures, audio
ferrotwin build android --abis x86_64          # debug APK for the emulator
```

Use an emulator with no accounts signed in, because Live streams the app's screen and audio to the
model. Start the brain on the computer's loopback (`freefall serve`, default `127.0.0.1:8765`). Then:

```sh
scripts/device-run emulator-5554 config.json [request.wav]
```

The script installs the APK, turns on the accessibility service and makes the floating button
Freefall's Stop. It runs `adb reverse tcp:8765 tcp:8765`, which keeps the brain on loopback. It then
copies `config.json` to the app's `files/freefall.json` and starts the app:

```json
{"brain": "ws://127.0.0.1:8765/v1/session", "package": "com.android.settings",
 "mode": "dry-run", "request": "what's on this screen?", "autostart": true,
 "live": false, "recording": "request.wav", "spoken_request": "What app is open?",
 "provider": "gemini-live:gemini-4-live"}
```

With `"live": true` the app starts Live. An emulator's microphone hears nothing, so a test can give
Live a spoken request instead. `recording` plays a WAV file (16-bit PCM). `spoken_request` has
Android's text-to-speech say the text into a WAV first. Text-to-speech is only test input: the
agent's replies come from the Live model. Watch it with
`adb logcat -s ferrotwin:I | grep freefall:`.

Never `am force-stop` the app: Android turns its accessibility service off when you do.

## A real phone, over Tailscale

The session socket carries the screen, the microphone and the commands, so the brain leaves
loopback only like this:

- It listens only on the computer's Tailscale address. The tailnet's WireGuard encrypts the plain
  `ws://`. `freefall serve` refuses `0.0.0.0`, LAN addresses and anything else.
- Every handshake must carry the session token (`Authorization: Bearer`). Without it the brain
  answers 401. The client refuses an off-machine brain unless it has a token and the address is a
  Tailscale one.

```sh
freefall serve --host "$(tailscale ip -4)" --token-file ~/.freefall/session-token   # made 0600 if missing
ferrotwin build android --abis arm64-v8a
scripts/device-run SERIAL phone.json      # adb over USB or wireless debugging
```

`phone.json` has `"brain": "ws://<tailscale ip>:8765/v1/session"` and `"token"`, the file's one line.
Keep the file private and delete it after the push. The phone must be on the same tailnet.

On a phone with your accounts, Live sends the bound app's screen and your voice to Google. Google may
use free-tier API data. Pick a harmless app and start in dry run.

## Permissions and Live on the phone

The app's Permissions card shows accessibility, the microphone and notifications, with a button
for each one that's missing. Android greys out the accessibility switch for sideloaded apps until
you allow it under App info › ⋮ › Allow restricted settings. There's no screen-recording or
overlay permission: Freefall sees the app in front through accessibility. With Freefall's own
screen in front, the log shows `no frame` and the front windows.

"Freefall may use" picks the reach before a session starts:

- **One app:** the package typed below it. Freefall reads, captures and acts in that app alone.
- **Whole phone:** whatever app is in front, never Freefall's own screen (where Approve and Stop
  are), the notification shade or the keyboard, which are system windows. Every launcher app is
  readable, and an app first seen in front (the home screen) joins them. `open "App"` launches an
  app by its name. Everything Freefall sees goes to the brain's models.

While Freefall is at work (Live listening, or a task running), the screen's edge glows green; connected and idle, it doesn't. The glow is an accessibility overlay
(ferrotwin's `edge_glow`): it takes no touches and is never in a frame or an element table.

Start Live turns on the mic while Freefall is in front, because Android silences a mic started from
the background. You stay in Freefall until a
task starts, which brings the app it works in forward. What Live hears and says shows in its
notification, which also has Stop. Stop ends the session. The app logs to `files/freefall.log`
(`adb shell run-as dev.freefall.android cat files/freefall.log`). Reconnects append to it; each
Connect keeps the five logs before it as `freefall.log.1` (newest) to `freefall.log.5`.

To update a phone in use, run `scripts/device-update SERIAL`. Android ends the app to swap it and
starts it again for the accessibility service; the updated app then connects again by itself, with
Live as it was, and nothing opens on screen (`src/update.rs`). It refuses while a task runs. A
session you stopped stays stopped.

To have one model decide and another talk, set `provider` to the planner (for example
`anthropic:claude-sonnet-5-5`) and `live_delegate = true`. The Live model then only listens and
speaks: it hands every screen question and task to the planner and reads back its answer.

To have Freefall report its own problems, set `report_cmd` in the brain's config (never from
`./freefall.toml`). The brain runs it with a short report on stdin when a task fails, and when you
tell Live "report this". The report holds the task, how it ended, the last lines with their results,
the lines you had to approve and the run record's path. For a T3 Code thread whose agent fixes
Freefall, use `report_cmd = ["t3", "thread", "send", "THREAD_ID", "-"]`. Reports include what you
asked for and what was typed, so send them only to something of your own.

A task runs until it's finished: when it needs your yes for a step, the model writes
`ask "..."`, the Approve/Deny card comes up, and the run goes on with your answer. It stops
early only at the step limit (`max_turns`) or the time limit (`max_seconds`, not counting waits
for you), and then the phone shows a "Freefall stopped" card that says which. Every run's record
keeps the limits in force; `freefall runs-stats RUNS_DIR` says how often runs hit them and how
many steps finished tasks took, to choose the limits.

Per-app notes (`freefall notes add Instacart "..."`) work on the phone too: it tells the brain
which app is in front, and the planner gets that app's notes. With notes on, Live also saves one
when you say "remember that in Instacart ..." (or with no app named, for the app in front). It saves
only within a minute of hearing you, never from what's on the screen. When `open "App"` finds no
such app, the phone answers with the closest names and the planner tries again, in Drive too.

## Tested on a phone

These runs used a Pixel 11 Pro on Android 17, paired over Tailscale, with the brain on the devbox's
tailnet address and a token. In dry run, for "what's on this screen, and how would I turn on dark
theme?", Gemini described the open Wireless debugging page and answered without acting.
Live heard the spoken request and answered aloud once the mic started with Freefall in front
(peaks near 5400 of 32767). Started from the background, Android silenced it.

## Tested on the emulator

These runs used an Android 16 emulator with no accounts, the free-tier Gemini key, the planner
`gemini:gemini-4-hydrogen` and Live `gemini-live:gemini-4-live`, all in Settings:

- **Dry run:** frames and the element table reach the brain. The planned lines (`press #1`, `scroll`,
  `click`) come back as dry-run results, and the screen doesn't change.
- **Voice:** "What app is open? Answer in one sentence." got a 2.4 s spoken reply. Android listed
  Freefall's AAudio player with `usage=USAGE_VOICE_COMMUNICATION`. For barge-in, a second question
  came 7 s into a 24 s reply: the reply stopped after 6.8 s, and the second answer played.
- **Live:** for the spoken request "What app is open, and what can I do on this screen?", the log
  showed `heard:` with the request and `agent: That is the Settings app. You can manage your Wi Fi,
  mobile data, hotspot, and airplane mode here.`
- **Background:** for "turn on dark theme", Gemini pressed Navigate up, Display & touch, then Dark
  theme, and called the task done (`cmd uimode night` reported `yes`).
- **Confirmation:** for "open the passwords and accounts settings", the gate asked before pressing
  "Passwords, passkeys & accounts". Freefall came forward, Approve let the press run, and the task
  finished. A prompt left unanswered was denied after 60 s, and the task stopped.
- **Token:** with the brain on the tailnet address, the app without a token refused to connect.
  With a wrong token the brain answered 401. With the right one, the session ran.
- **Stop:** tapping the floating accessibility button after the first press of a multi-step task
  showed `stopped by you`, and nothing more ran.

## Not done yet

- **Typing the token on the phone:** ferrotwin has no masked text field yet, so the token comes
  only from `freefall.json`, pushed over adb.
- **Keys:** there's no `press enter` (ferrotwin has no IME action yet). Tap the on-screen button.
- **`open "App"` with one app:** the core opens only the bound app, by its package name. The app
  opens it when the session starts.
- **Takeover:** the user's own touches aren't observed, so they don't interrupt a batch.
- **Dialog windows:** frames show the app's top window. A dialog that isn't full screen is framed
  with the core's 8 px crop padding, so coordinates on it may be off by up to 8 px. Element lines
  aren't affected.
- **Drawing (`draw`) and routines** aren't advertised.
