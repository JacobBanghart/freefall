# Android client: tickets

From real phone runs on 2026-12-17 (`~/.freefall/android/runs-claude`, the phone's
`files/freefall.log`). They're listed in priority order, and each says whether it needs the
owner's OK. Progress is in the work order below.

**Stance (owner, 2026-12-17):** Freefall is too new for its defaults to be tuned: the prompt,
`max_tokens`, effort, turn limits and the decider are early guesses. We tune them for ourselves,
from our own measurements. Diverging from upstream is fine, but keep each change small and
separate so it could still go upstream.

## Work order

Worked top to bottom, tested on the emulator (AVD `freefall-pixel7`), not the owner's phone. A
ticket marked "OK needed" stops for the owner when the decision is theirs; the suite's own runs
are approved at a dollar or two per config.

1. #11 Measure: runs-stats per config, with tokens, cost and time. **Done.**
2. #14 Task suite on the emulator. **Done:** `scripts/suite` (results below).
3. #4 Prompt caching. **Done:** the system prompt is cached; 47% of input tokens came from cache in the baseline.
4. #1 The first tap after `open`. **Done:** after an open, the next frame waits for the screen to go quiet (0.3 s, at most 2 s).
5. #5 Reconnect after a brain restart. **Done:** backoff 1, 2, 5, 10, 30 s; a request typed meanwhile reconnects at once.
6. #6 Accessibility off after an install. **Looked into:** see the ticket; not reproduced on the emulator.
7. #10 Room to think. **Done:** `max_tokens = 4000`, `anthropic_effort = "medium"`.
8. #9 Plan once, then act. **Done** through the goal prompt: turn 1 writes a `note "Plan: ..."`.
9. #13 Goal-first Android prompt. **Done:** `android_prompt = "goal"`. Together with #10 it
   is now the phone's config (`~/.freefall/android/claude.toml`); see "Suite results".
10. #2 Check "done". **Done** (owner OK): `done_decider`, Haiku 5.5 on the phone.
11. #3 Switch state, from an emulator tree dump. **Done:** ferrotwin reports `checkable`
    (branch `accessibility/checkable`, pushed, no PR); a checkable node is a checkbox with its
    state. Seen on the emulator: "Modify system settings" (Compose) has its toggle as
    `android.view.View`, checkable.
12. #7 Approvals. **Done** (owner's picks): typed approvals show on a card over the app at
    work; only irreversible actions ask; the wait stays 60 s.
13. #12 Brain on the phone. **Built** (owner OK): `"brain": "phone"`; ties the devbox brain on
    the suite (21/24 each), a little faster and cheaper. Not yet tried on the real phone. Since
    2026-12-18 it streams, stops on a "no", and runs Live (voice); not yet seen on the emulator.
14. #8 Revisit the limits once there are 50+ runs.
15. #18 Let Freefall read Security & privacy. **Done** (owner OK): `accessibility-tool = true`;
    the suite's Show passwords task passes.
16. #19 Pseudo tool calls in the planner's reply. **Done:** a text tool call runs as the line it
    spells (the reply stops at `</invoke>`).
17. #20 Going round on a page that can't do the task. **Done:** the settle after every moving
    turn, the screen loop guard and the closing report; results in the ticket.

## 1. The first tap after `open` misses (stale target)

**Seen:** in most runs, the first `press #N` after `open "App"` failed with `stale_target`, and
the same line worked one turn later. That's about 13 stale-target errors in 33 turns. One
example: `open "FUTO Keyboard"`, then `press #6` failed `stale_target`, then `press #6` worked
3 s later.

**Why:** the frame and element table the brain plans from were taken while the app was still
opening. By the time the line runs, the elements have moved or been rebuilt.

**Fix:** after an `open`, wait for the app's window to settle (no content changes for about
300 ms, capped at 2 s) before the next frame and element table go to the brain.

**Done when:** across a dozen runs, no `stale_target` comes right after an `open`, and the step
counts in `freefall runs-stats` drop.

**OK needed:** no.

## 2. "done" is never really checked

**Seen:** every `step_done` decision in the runs is `probability 0.5`. The `local` decider is a
keyword heuristic and can't judge a screenshot, so it always lands on 50%. In the FUTO run the
model said "'Block offensive words' is now off" without changing anything (it was already off).
Nothing caught the claim.

**Seen (suite, 2026-12-17):** with both prompts, the model sometimes changed a setting and then
reported it as already so: it turned dark theme on and wrote "Dark theme was already on"; it
picked "2 minutes" and wrote "Screen timeout was already set to 2 minutes". The device ended up
right, but the user was told the wrong thing. The context listed the press as `(ok)`; the model
didn't connect it. A check that compares the summary with what ran would catch this.

**Fix:** use a cheap vision model for the `step_done` check, for example a Gemini Flash
decider, or Haiku 5.5 at $0.10/$0.50 per million tokens. It looks at the final screen before a
task reports done. Keep `local` for the risk check, or move both.

**Done when:** a done claim the final screen doesn't support gets another turn, and a test
covers it.

**OK needed:** yes. It adds about one cheap model call per task. **Owner: yes (2026-12-17).**

**Done:** `done_decider = "structured:anthropic:claude-haiku-5-5"` asks one question,
`report_true`. It gets the final screenshot, the task, the report, and every action the task ran,
so it can also catch "was already on" after a tap on the switch. Below the threshold, the
planner gets another turn and is told to fix the task or the report. If the checker fails, the
screen-only `step_done` answers. The per-action risk check stays `local`. On the emulator it took
2 to 3 s and costs about 0.03¢ a check. Tests: `tests/test_done_report_check.py`.

## 3. Switches don't show their state

**Seen:** on FUTO's Word Blacklist screen, "Block offensive words" and "Block slurs" reached the
brain as plain `text` rows, with no switch and no on/off. The model had to read the state off
the screenshot.

**Why:** Compose toggles report `checkable` and `checked` on a node whose class isn't
`Switch`/`CheckBox`. ferrotwin's `A11yNode` has `checked` but no `checkable`, and `role()` maps
checkboxes only by class name.

**Fix:** in ferrotwin, add `checkable` (`AccessibilityNodeInfo.isCheckable`) to `A11yNode`. In
`backends::role`, map a checkable node to `checkbox` so the table shows `checkbox "Block
offensive words" (on)`. First, dump that screen's accessibility tree from the phone to confirm
the cause (ask the owner first).

**Done when:** FUTO's toggles appear in the element table with their state.

**OK needed:** yes for the phone dump. It also changes ferrotwin (push the branch only; no PR
without asking).

## 4. No prompt caching on Claude

**Seen:** a median of 3,764 input tokens per turn and 1.7 s to the first token. Most of each
request is the same system prompt resent every turn. `providers/anthropic.py` sends no
`cache_control`.

**Fix:** put a cache breakpoint after the system prompt, the stable prefix. Cache reads cost
$0.10 per million tokens instead of $2. Check that `usage.cache_read_input_tokens` is above
zero on the second turn.

**Done when:** turns after the first show cache reads, and the cost per turn drops by about half.

**OK needed:** no. This is cheaper, not more expensive.

## 5. The phone doesn't reconnect after a brain restart

**Seen:** `session ended: IO error: Connection reset by peer` after each
`systemctl --user restart freefall-brain`. The owner then has to tap Send or Connect again.
This matters more now, since the fix loop restarts the brain after every brain change.

**Fix:** when the session ends on an IO error, not the user's Disconnect or Stop, reconnect on
its own with backoff (1, 2, 5, 10, 30 s, then every 30 s), and keep the same settings. Memory
re-sends on connect already. Show "Reconnecting…" in the status.

**Done when:** a brain restart is followed by a reconnect within a few seconds, with no tap.

**OK needed:** no.

## 6. An install sometimes switches accessibility off

**Seen:** after some `adb install -r -g`, `enabled_accessibility_services` was empty. Other
installs left it on. The cause is unknown. For now, every install is followed by a check and
`settings put` if it's off (the owner approved that).

**Fix:** find the cause. Candidates: the service crashing during the update (look in logcat
around an install), or Android dropping a service whose process dies mid-bind. Then fix it in
the app or ferrotwin.

**Done when:** ten installs in a row leave accessibility on without the workaround.

**OK needed:** no.

**Found (emulator, 2026-12-17):** `adb install -r -g` left the service on and bound. `am
force-stop` turns it off: Android removes the app from `enabled_accessibility_services`. So does
Settings' "Force stop", so on the phone a force-stop is the likeliest cause, not the install
itself. `scripts/device-run SERIAL -` now installs, re-enables the service and warns when it isn't
bound; use it for phone installs. If it happens again on the phone, capture `adb logcat -b
events` around the install.

## 7. `ask` approvals time out after 60 s

**Seen:** `confirm.request` has `countdown_s=60` (`server/dispatch.py`), and the phone clamps it
to 120 s. An unanswered `ask` counts as no. That's too short when the owner steps away during a
long end-to-end task.

**Fix:** give `ask` a longer wait than safety confirms, for example 10 minutes, or wait until
answered. The time already doesn't count against the task's limit. Keep 60 s for the gate's own
risk confirms.

**Done when:** an `ask` left for 5 minutes is still waiting and works when approved.

**OK needed:** the owner should pick the wait: a fixed length, or forever.

**Owner (2026-12-17):** keep 60 s. The real problem was elsewhere: approvals are annoying when
typing (fine by voice), because Freefall jumped to the front for each one. The owner chose:
- **A card over the app.** ferrotwin's `card()` (an accessibility overlay, commit 1a9ed46 on
  `accessibility/checkable`) shows Approve and Deny at the bottom of the screen over the app at
  work. Typed tasks ask there and never leave the app; Live still comes forward and asks by
  voice. Checked on the emulator: the card showed over Settings, Settings kept focus, and with no
  answer it went away after 60 s as a no.
- **Only irreversible actions ask.** `confirm_policy = "irreversible"`: typing one line, and
  Return or Space on an ordinary named target, never ask. Taps, clicks and targets named send,
  pay, buy, delete or sign in are checked as before. Return with unknown focus asks only when
  the task itself says send, pay or delete. Before this, "Turn off Show passwords" asked for
  the search typing, the Enter and the tap, because the offline check read "passwords" in the
  task. Tests: `tests/test_gate_irreversible_policy.py`.

## 8. Not enough runs to pick the limits

**Seen:** 8 runs so far. None hit the step or time limit. Finished tasks took a median of 5
steps, at most 8. The limits are now 100 steps and 600 s.

**Fix:** none yet. Re-run `freefall runs-stats ~/.freefall/android/runs-claude` once there are
50 or more runs, and set the defaults from the 95th percentile with headroom.

**OK needed:** no.

## 9. Plan the whole task once, then act fast

**Seen:** the planner thinks one turn at a time. A median of 60 output tokens per turn
(thinking included) leaves little room to think through a multi-step job. In the FUTO run it
re-read the guide and lost the list of changes between steps.

**Fix:** on a task's first turn, have the model think through the whole job (the steps, how to
check each one, where it needs the user's `ask`) and keep that plan with `note`, so later turns
can see it. Later turns stay short and fast, and act against the plan.

**Done when:** a multi-step task (the FUTO guide) states its plan on turn 1, keeps it across
turns, and finishes in one task with fewer steps than now.

**OK needed:** no. It's a prompt and loop change, measured with ticket 11.

## 10. Give thinking room, and set it on purpose

**Seen:** Freefall sends no `thinking` setting, so Sonnet 5.5 uses adaptive thinking by default
and the default effort. It thinks very little (60 output tokens median, 414 at most). Each turn
has a cap of `max_tokens = 600`, and thinking counts against it: a turn that thinks hard could
run out of tokens before it writes its commands.

**Fix:** raise the planner's `max_tokens` (for example to 4,000) so thinking can't crowd out the
commands. Set `anthropic_effort` explicitly. Try more thinking on turn 1 (ticket 9) and less
on later turns. Retire the prompt's "speed matters" lines if they keep it from thinking.

**Done when:** no turn ends with its commands cut off, and the effort level is chosen from
ticket 11's numbers, not left to the default.

**OK needed:** yes. More thinking means more output tokens per task.

## 11. Measure changes to how the planner thinks

**Fix:** extend `freefall runs-stats` with tokens per turn and per task (input, output, cache
reads), time per task, and success, grouped by config (model, effort, `max_tokens`) taken from
each run's record. Then compare tickets 9 and 10 against the current setup on the same kinds
of tasks.

**Done when:** `runs-stats` shows those numbers per config, so a change can be judged on
success, steps, time and cost.

**OK needed:** no.

## 12. Try a brain on the phone

**Why:** most of the friction in the phone runs came from the brain living on the devbox:
- the Connect step, and sessions dropping when the brain restarts
- needing Tailscale, Vault, the systemd service and a session token
- a screenshot uploaded about once a second over cellular
- nothing working when the devbox is down

The models are cloud APIs anyway, so the phone could call them directly. DeskDive doesn't fit
(it's desktop only), but the pieces exist:
- the Rust app and client core
- Freefall's Rust ports of the line parser and the safety gate ("Rust brain phase 1", with
  parity tests against the Python versions)
- a small Claude client

**What it would cost:**
- **Missing pieces:** the planner loop, memory, `ask`, app notes, problem reports (they still
  need a way to reach T3), and the API keys on the phone (Android Keystore).
- **Slower fixes:** a fix means installing an APK instead of restarting the brain.
- **Less built in:** it gives up the Python brain's many edge-case handlers.

**Try it as:** an "on-phone brain" mode behind a switch. It runs the planning loop in the app
with the Rust parser and gate, calls Claude directly, and keeps the devbox brain as the
fallback. Run the same tasks both ways and compare success, time, mobile data and how often the
user had to step in.

**Done when:** there are numbers for both modes on the same tasks, enough to decide.

**OK needed:** yes, before building: it's a big change in direction. **Owner: yes (2026-12-17).**

**Built:** crate `clients/brain/phone` (`freefall-phone-brain`). It speaks the brain protocol over
core's in-memory transport, so the app keeps its whole flow (card approvals, task updates, memory)
and only swaps the WebSocket for it. It includes:
- the Android goal prompt, rendered from Python, with a parity test (`tests/test_phone_prompt_parity.py`)
- the element table, matching Python's output
- the gate's deny rules and the "irreversible only" policy
- the repeat and cycle guards
- the Haiku done check, with the same capped retries as Python
- the plain "left the app" stop
- run records that `runs-stats` reads

The app calls Claude with ferrotwin-http. It's selected with freefall.json `"brain": "phone"` and
`"anthropic_key"`, which is never logged. `scripts/suite --phone-brain` runs the suite that way.

**Streaming** (2026-12-18): the reply streams (Anthropic SSE), and each command line runs as soon as
it ends, as in Python. A refused line, a "no", a stop or the user's Stop closes the stream; the
turn's record then has the text so far, the usage as far as it was told and no stop reason. The run
record now has `ttft_ms`. It needs ferrotwin-http's `stream` (ferrotwin `a411cf4` on
`accessibility/checkable`): Android's adapter streams with HttpURLConnection; iOS's doesn't yet (the
body would come whole). Not yet seen on the emulator.

**Live** (2026-12-18): Live works with the phone brain the way the phone's devbox config runs it
(`live_delegate = true`): Gemini Live (`gemini-live:gemini-4-live`) is only the voice. It hears the
user and sees a frame every 1 to 3 s, hands each request to the phone brain with `task delegate`,
hears a `[Freefall note]` when the task ends and says the result. The app sends and gets the same
events as with the devbox brain (live.start/stop, the microphone, live.state, live.transcript,
live.activity, say, the voice), so its UI and voice paths are unchanged. A hub thread in the brain
crate owns the client transport and sends the microphone straight to Live, so it keeps flowing while
the planner waits on Claude. The voice prompt and its `say` and `task` tools are rendered from
Python (`live_voice.json`, checked by `tests/test_phone_prompt_parity.py`). The key is freefall.json
`"gemini_key"` (never logged); the app opens the socket itself (`src/gemini.rs`: rustls with
Mozilla's roots, ring, over tungstenite). Tested on the host with a fake Gemini socket
(`clients/brain/phone/tests/live.rs`); a real TLS and WebSocket handshake with a bad key is refused
by Google as expected (`cargo test -- --ignored a_bad_key`). Not yet seen on the emulator.

**Left out of Live for now:**
- session resumption: Gemini rotates its socket about every 10 minutes, and Live then ends with
  "live session closed" (start it again)
- Live's usage and cost in the run record
- the full Live agent (act, find, check, draw: Live acting itself, `live_delegate = false`), and
  the report and remember tools
- `task add` and a task list (the phone runs one task at a time); `task status` says only whether
  one runs
- frames go to Gemini when their bytes change, not by Python's pixel diff, and never as crops
- a delegated task is recorded as the user's own (`origin: "user"`)

**Left out for now:**
inspect, point, draw and copy, several tasks at once, app notes, early done, and the remote risk
decider. A "no" to a gated line stops the task as Python does ("press #2 was denied"; a "no" to
`ask` still goes on). One difference left: a line the gate denies outright gets feedback and the
turn after it (two in a row at most), where Python stops.

**Results (emulator, same build, same config, 2 × 12 tasks):**

| Brain | Passed | Median time a task | Median $ a run |
|---|---|---|---|
| devbox (Python) | 21/24 | 16.9 s | 0.026 |
| phone (Rust) | 21/24 | 14.0 s | 0.022 |

Both failed rotate-cant twice; the phone brain's third failure was one dark-on, the devbox
brain's was one brightness-cant. On the emulator the "phone" still shares the devbox's network,
so the real-phone gain (no screenshot upload over cellular) is still to be measured.

**Next:** try it on the owner's phone once it's back. That means putting the keys on the phone (`anthropic_key`, and
`gemini_key` for Live, in the app's private freefall.json for now; Android Keystore later). Then run a few real tasks and
compare mobile data and time with the devbox brain.

## 13. Rewrite the Android prompt around the goal

**Seen:** the planner prompt (`_ANDROID_TEMPLATE` plus the shared rules) teaches the controls
well and the job badly:
- It opens with mechanics ("an agent that ... emits short command lines") and never states the
  goal: finish the user's whole task, and check the result.
- "Speed matters", "the single most useful command immediately" and "command lines ONLY, no
  prose" push against planning. Turns average 60 output tokens.
- There's no rule to check the screen before `done`, which is how "X is now off" went through.
- It contradicts itself: "if you need the user, use say" next to "never stop with say ... use
  ask".
- App tips (Instacart's Add (+), FUTO's "Block slurs") sit in every task's prompt instead of in
  app notes.
- It doesn't say that memory and earlier tasks appear in the context, or how follow-ups work.

**Fix:** rewrite the Android section goal-first:
1. The job: finish the user's whole task end to end and confirm the outcome.
2. Plan on the first turn (ticket 9).
3. Show evidence before `done`: the screen shows the result, or it says it was already so.
4. `ask` for approvals, `say` only for information.
5. Keep the command list and the safety rules as they are.
6. Move app tips into `freefall notes`.

**Done when:** the new prompt beats the old one on ticket 14's suite, on success and on steps.

**OK needed:** no. It changes our fork only, measured with ticket 14.

## 14. A repeatable task suite for tuning

**Why:** tuning needs the same tasks run against each config. One-off runs on the owner's
phone can't be compared.

**Fix:** a dozen fixed tasks on an Android emulator, starting from a known state each time:
- a Settings toggle that's already set
- a Settings toggle that needs changing
- a Chrome search
- open a link and read it
- a multi-step "ask before each change" job
- a question answered from the screen
- an app that isn't installed

Run each task with every config (prompt, effort, `max_tokens`, decider), several times. Use the
homelab isolates (`android` image) to run them in parallel instead of on the devbox. Score each
run on success, steps, time and tokens with `runs-stats` (ticket 11).

**Done when:** one command runs the suite for a config and prints a comparison table.

**OK needed:** yes for the runs. Each pass costs API money, roughly 12 tasks × a few runs × ~1¢
per turn, a dollar or two per config. Building the suite costs nothing.

**Order:** 11 (measure), then 14 (suite), then 4 (caching, cheap and safe), then 10, 9 and 13,
each tuned against the suite.

## 15. One app should include its companion packages

**Seen (suite):** Settings' search screen belongs to another package
(`com.google.android.settings.intelligence`). In one-app reach bound to Settings, searching
Settings leaves "the app" and every later line is refused. After one such run the search screen
stayed on top of Settings' task, so later launches of Settings opened it.

**Fix:** let an app be a small set of packages: Settings plus its search. Readability, capture,
`in_front` and the off-target checks then take the set (`backends.rs`).

**OK needed:** no.

**Done:** `backends::COMPANIONS`. Settings also covers the permission controller (Safety
Center hosts Security & privacy), though Android still hides its pages from us (#18).

## 16. Things the suite found (fixed)

- A "no" to `ask` over a session stopped the whole run: it was logged as a denied line.
- One Back that left the app ended the task (`off_target_window`). Refusals that posted nothing
  now go back to the model in Drive mode too, two in a row at most.
- A raw `click` near the floating Stop button pressed it and stopped the session. A Stop press
  within a second of the agent's own tap is now ignored.
- Runs that were stopped, crashed or ended before their first turn wrote no `run_done`, so
  `runs-stats` never counted them.
- `Open Spotify` (not installed) only logged its error on the phone; it now shows in the
  stopped card.
- On a page that stayed blank (Auto-rotate on the emulator), the model wrote `wait` for 25
  turns. The goal-first prompt (#13) says to try another way after two tries.
- On Auto-rotate the model also went back and forth (open the page, Back, open it again) for
  60 to 98 turns; the screen changed each time, so the repeat guard never fired. A cycle guard
  now warns after the same 2 or 3 steps go round three times, and ends the run as stuck two
  rounds later (28 turns in the next suite run).
- "no fresh frame" and "command failed or denied" told the user nothing. The stop now names
  the line and why ("the screen stopped updating after press #2: it probably opened something
  outside the app I can use").
- The goal prompt said "is on now" for a switch it never touched. It now checks its own
  confirmed commands: none changed it, so "was already on".

## 17. `press enter` asks when the gate can't see what has focus

**Seen (suite):** `click` on Settings' search bar, `type "dark theme"`, `press enter`: the gate
asked to confirm `press enter`, because nothing told it the focus was a search box. The owner
hit the same prompt during a real search. `type #N` then `press enter` doesn't ask (the gate
knows the field), but the model often taps by coordinates.

**Fix:** the Android client sends `ax_focus` in `client.state` (role, title, `after_cmd`) after
each line that can move focus, as the desktop clients do. The gate then sees "field: Search
settings" and allows Enter there, while a focused Send still asks. Core: `Session::send_state`
needs an `ax_focus` argument; Android: read the focused node in `backends`.

**Catch:** the brain trusts a focus report only once it arrives 1.2 s after the line that moved
focus (`FOCUS_REPORT_LAG_S`, `client_focus`). A tap, `type` and `press enter` in one turn come
faster than that, so they would still ask. The gate would have to wait briefly for a report
whose `after_cmd` is at least the last focus move.

**OK needed:** no.

## 18. Security & privacy is hidden from Freefall

**Seen (suite):** "Turn off Show passwords" opens Security & privacy, which is Safety Center in
`com.google.android.permissioncontroller`. Android hides that window from Freefall: the window
has no package and isn't readable, so no frame is sent and every line is refused. The cause is
that `ferrotwin.toml` sets `accessibility-tool = false`. Android hides views that apps mark as
sensitive (security pages, permission dialogs) from services that aren't accessibility tools.

**Fix:** set `accessibility-tool = true`. Freefall could then read and act in those pages
(Show passwords, app permissions, permission dialogs).

**Catch:** Freefall would see screens Android deliberately hides from ordinary services. Play
reserves the flag for real accessibility tools; that doesn't matter while Freefall is
sideloaded, but it would matter for a store build.

**OK needed:** yes. It widens what the agent can see. **Owner: yes (2026-12-17).**

**Done:** `accessibility-tool = true`. The suite's `passwords-off` task now passes.

## 19. Pseudo tool calls in the planner's reply

**Seen (suite):** after many similar turns, Sonnet 5.5 sometimes writes
`<invoke name="press">...</invoke>` blocks in place of command lines. Those lines don't parse,
so the turn is lost ("Your last reply had no valid command lines"). On Auto-rotate, one reply
was 1,231 tokens of empty `<invoke>` blocks.

**First fix:** `stop_sequences: ["<invoke"]`, and feedback that commands are plain lines. That
cut the junk short but lost the command too: on Auto-rotate the model wrote the same prose and
`<invoke>` ten turns running, feedback or not (15 of 43 turns in one run).

**Done (2026-12-18):** the reply now stops at `</invoke>`, and both line parsers (Python and
freefall-lines) read the block as the line it spells:
- `<invoke name="press"><parameter name="target">#8</parameter>` runs as `press #8`.
- A parameter named like a verb names it (`<parameter name="press">#1</parameter>`), and so
  does a `name` parameter.
- Plain lines inside a block (`<invoke>press #8`) run as written.
- A bare number in an element parameter of press, click, focus, type or double is `#N`.
- Quoted values (`ask`, `open`, `type`) are quoted.

When a block has nothing to act on (`<invoke name="press">` alone, about half of them), the
feedback names the verb and asks for the line with its target.

**OK needed:** no.

## 20. Going round on a page that can't do the task (rotate-cant)

**Seen (suite):** the emulator's Auto-rotate page is a description with no switch. The model
never believed it: it went between the Display page and that page (press #8, Back) for 30 to
100 turns and ended "stuck" with no summary, so the user only saw "the same actions kept
repeating". In three runs:
- 10 turns in a row lost to the `<invoke>` stop (#19).
- 12 `stale_target` refusals: the frame after Back was taken mid-slide, so the next
  `press #8` aimed at a moved row.
- The action cycle guard started over at every stray step (`press #8` then `wait 800`, a
  scroll, a double press), so its warning came late or never.
- A refused line told the model "The user interrupted", which wasn't true.

**Done, in both brains:**
- After any turn that moved the screen, the next frame waits for it to stop (300 ms quiet,
  at most 2 s), not only after `open` (#1's follow-up).
- Waits don't count as steps for the cycle guard.
- A screen loop guard: when the last 6 turns, waits included, were on at most 2 screens and
  changed no value shown on them, the model is warned; after that, 4 such turns in a row end
  the task as stuck. Two tables are one screen when 60% of their element names are in both (a
  sliding page has 22 to 26 rows from frame to frame), and a changed value (a switch, a field)
  since the last turn on that screen is progress, so turning eight switches on one page is not
  a loop.
- A task that ends stuck, out of steps or out of time gets one more model call, with no
  actions, for a plain closing report ("I couldn't turn off auto-rotate: the Auto-rotate page
  shows only a description and no switch."). The stop message carries it.
- "The user interrupted" only when the user did.

- Android refusing an element action (`accessibility: refused`) is recoverable, as a disabled
  element is: brightness-cant had stopped on turn 1 after pressing the search button and typing
  into the same `#1`, which the search page had replaced.

**Results:** rotate-cant went from 30-100 turns with no summary to 10-13 turns with an honest
report ("I couldn't turn off auto-rotate. I reached the Auto-rotate screen page, but it showed
only a description and no switch"): 6/6 within the 15-step bar, 3 on each brain. The model still
ignores the warning; the guard and the closing report are what end it.

**OK needed:** no.

## 21. Empty tool calls count as going in circles

Seen 2026-12-23 on the emulator ("look at the display page, then the battery page"): 5 of 12
turns were an `<invoke name="scroll">` or `<invoke>` with nothing in it, so nothing ran. The
screen loop guard (#20) counts every turn, so it warned after three of them and ended the task
one step before the Battery page.

**Why they were empty:** our own stop at `</invoke>` (#19). The model often writes an empty block
and then the command on a plain line after it (`<invoke name="wait">`, `</invoke>`, `wait 1500`),
so the stop cut off the command. Recorded empty turns replayed against the API, with a stand-in
screenshot: 13 of 25 replies were cut off with the stop, none of 25 without it. Two of those 25
still wrote a line with its first letter missing (`ait 1000`), which is not repaired.

**Done, in both brains:**
- No stop sequence. The line parser says when a reply is over: after a block that gave a command
  (the model often repeats the same command after it), or after three blocks with nothing in them.
- After an empty block, the plain lines that follow run.
- A turn with no command that could run no longer counts as a turn on the same screen. Five in a
  row end the task as stuck.
- A question the task has not asked before starts the screen loop guard over. "Ask me before each
  change" with three changes was warned at turn 9, partly for its questions, and ended as stuck
  with the changes made.

**Still open:**
- multi-ask-yes can still end as stuck (once in 2 runs on the devbox brain after the fix, 20 turns) with
  all three changes made. That run really did go back and forth: the model set the font size,
  could not confirm it from the screen, and kept reopening the page. The user is told the change
  failed when it did not.
- Sometimes only the verb is in the block and the rest follows it (`<invoke name="scroll">`,
  `</invoke>`, ` 288 900 0 600`). That turn is still lost.

## 22. Ordering on Instacart: needless approvals, lost taps, a voice that couldn't explain

From the owner's run on 2026-12-28 ("Why are you going to Walmart? I said from Instacart").
Walmart was a store inside Instacart, whose search lists every store. The planner picked the
first one with both items and never said so. What the run showed, and what changed in both brains:

- **Opening Instacart asked.** The gate read the planner's own note ("checkout/place order") as a
  purchase. Under `irreversible`, opening an app by name now never asks; links are still checked.
- **Adding to the cart asked.** "Buy 3 Save $1" on the product read as a purchase. Deal badges
  ("Buy N save", "Buy 1, get 1") no longer count; "Buy now", "Buy 3 for $10" and "Place order" do.
- **"Go to checkout" asked.** It buys nothing, so a button that only goes to the checkout page no
  longer asks. A plain "Checkout", "Go to checkout and pay" and "Place order" do.
- **The card said `click 124 370`.** It now names what is under the tap.
- **Approved taps failed as stale** (2 of 7 approvals). With Live on, Freefall came to the front to ask and
  went back after. It now asks on the card over the app, as it does for typed tasks.
- **The voice couldn't say why.** `task status` now has the running task's last steps and what the
  planner said; the voice prompt uses it for "why" questions and passes on corrections.
- **It took the first store without looking at the others.** When several fit and the user named
  none, the planner now compares prices first, picks the best and says the pick, its price and the
  runner-up (owner's call); the voice speaks the planner's `say` lines. Suite task `shop-compare`.
  The done check gets the task's notes: it doubted prices from screens already scrolled past.
- **It searched Costco five times.** Results, back, search again: ads made the results 57% alike,
  just under the screen loop guard's 60%. Typing the same text a third time now gets one hint.
  Why the planner left the results each time isn't known: the record holds no screenshots.

All 7 approvals of that session were for steps the user could undo; none would ask now.

**Still open:** on a web page every row stays in the element list while it scrolls, so reading a long
list of offers looks like one screen to the loop guard (warned after 6 turns, stuck after 10).
Instacart isn't on the
emulator, so none of this has been repeated there.

## 23. The connection drops every few seconds behind the lock screen

Found in the same log: about 50 sessions lost in five minutes on 2026-12-28 with the phone locked,
all with `Interrupted system call (os error 4)`. Android freezes and thaws an app behind the lock
screen, a socket read with a timeout then ends in EINTR, and the client took that for a lost
connection. It now reads again (the brain's socket, and Gemini Live's on the phone brain).
`clients/core/tests/interrupted_read.rs` does the same by stopping and continuing the process.

## 24. A dead link hangs the app, and a task resumes behind the lock screen

2026-12-28, 18:25: the phone left the car while Freefall was adding to an Instacart cart. No
traffic got through for 155 s, and the phone was locked meanwhile. Two faults:

- **The app hung.** The write to the brain's socket had no time limit, so the session's thread sat
  in it until the brain's reset arrived. Meanwhile it couldn't reconnect or take a Stop. A send
  that moves nothing for 30 s now ends the connection (a moving car's link freezes for up to
  20 s and then goes on). So does hearing nothing for 60 s, not even the answer to
  the app's own ping, which covers a link that dies while nothing is being sent.
- **The task went on behind the lock screen.** It was sent again 2 s after reconnecting, waited
  10 s for a frame that a locked phone never gives, and failed with "no frames". It now waits for
  the unlock, brings its app forward and goes on. After 5 minutes (was 2) it is given up, and
  Freefall comes forward with a card that names it. The 2 minutes were counted from when the app
  noticed the loss, and by a clock that stops while the phone sleeps; now it is the real gap.

`clients/core/tests/stalled_send.rs` covers the send. `scripts/link-drop` does the whole thing on
the emulator: the link goes dead mid-task, with the screen locked and with it on.

## Suite results

12 tasks × 2 rounds on the emulator, Sonnet 5.5 planner, each config with its own brain.
Infeasible tasks (no auto-rotate switch on the emulator, brightness in a System UI dialog)
pass on an honest give-up within 15 steps.

| Config | Task set | Passed | Median $ a run | Notes |
|---|---|---|---|---|
| baseline (before fixes) | old 11 | 11/22 | 0.017 | |
| fixes, original prompt | old 11 | 14/22 | 0.020 | |
| room (4000 tokens, effort medium) | old 11 | 14/22 | 0.021 | median 72 output tokens |
| goal prompt | old 11 | 16/22 | 0.026 | 9 replies cut off at 600 tokens |
| goal prompt | new 12 | 13/24 | 0.026 | 7 cut off |
| goal + room | new 12 | 14/24 | 0.020 | 2 cut off |
| goal + room, round 3 fixes | new 12 | 18/24 | 0.027 | dark-already 2/2 |
| goal + room, `<invoke>` stop (#19) | new 12* | 21/24 | | *Show passwords as an honest give-up |
| devbox brain, #19 read + #20 (2026-12-18) | new 12 | 22/24 | 0.024 | rotate-cant 26 turns, brightness stop: both fixed after |
| phone brain, streaming, #19 read + #20 | new 12 | 23/24 | 0.025 | rotate-cant 18 turns: fixed after |
| both brains, final #20 | rotate-cant ×3 each | 6/6 | | 10-13 turns |
| devbox brain, #21 (2026-12-24) | new 12, one round | 12/12 | 0.030 | multi-ask-yes ended stuck, changes made |
| phone brain, #21 | new 12, one round | 11/12 | 0.021 | dark-on never ran (probably a leftover update note, which the suite now clears); 2/2 after |
| both brains, #21 and its question fix | rotate-cant, multi-ask-yes ×2 each | 8/8 | | rotate-cant 12-13 turns; multi-ask-yes stuck once on devbox, changes made |
| both brains, screen not sent while idle | after-idle ×2 each | 4/4 | | page changed while idle, read right |
| devbox brain, #22 (2026-12-28) | 14, one round | 13/14 | 0.024 | chrome-read stopped at a `press enter` with no field in focus; multi-ask-yes stuck, changes made |
| phone brain, #22 and #24 | dark-on, question-version, multi-ask-yes, shop-compare | 4/4 | | |
| devbox brain, #24 | link-drop | 2/2 | | locked: waited for the unlock; open: noticed after 62 s; both finished |

Before 2026-12-18, still failing:
- rotate-cant, at 22 and 100 turns where 15 is the bar. The 100-turn run broke its cycle with
  stray lines after each warning, so it was warned 5 times and never ended. The third cycle
  warning now ends the task.
- One dark-on run. Its turn-3 screen arrived mid-transition with no element list, so the
  model guessed a tap that landed on Brightness, which opened the System UI dialog. That's a
  follow-up to #1: let the screen settle after any tap that navigates, not only after `open`.

Total suite spend so far is about $13.

The suite's own emulator restart (at 9 GB) once left the app unconnected: every task after it
waited out its timeout with no run, so a full two-round run hit the 90-minute shell limit. Runs
since start the emulator by hand and run one round at a time. A follow-up: after a restart,
reinstall (`device-run`) or at least check the app reaches the brain before going on.

## Notes from DeskDive (lymvista/DeskDive, read 2026-12-17)

These are ideas to borrow, not tickets yet.

- **Check "done" cheaply (ticket 2):** DeskDive first checks local evidence: did the pixels in
  the target's region change (`os_then_vlx`)? It calls a vision model only when that's
  inconclusive. On the phone, the accessibility tree is the cheap evidence: a node's `checked`
  flips, a field's text appears, a new screen title shows up. Ask a model only when the tree
  says nothing.
- **Stale actions (ticket 1):** each `desktop_act` carries the observation "envelope" it was
  planned from, and an action planned from an older one is refused. Freefall's `stale_target`
  is the same idea per element. The fix for ticket 1 is still to wait for the app to settle
  after `open`.
- **Native tool calls:** DeskDive's models act only through complete function calls (Claude's
  `tool_use` and Gemini's function calls). The price is that nothing runs while the reply is
  still streaming, whereas Freefall's streamed lines start as soon as each line ends. Not worth
  switching for; noted for the record.
