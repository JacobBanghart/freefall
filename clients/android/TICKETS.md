# Android client: tickets

From real phone runs on 2026-12-17 (`~/.freefall/android/runs-claude`, the phone's
`files/freefall.log`). None of these is started. They're listed in priority order, and each
says whether it needs the owner's OK.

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

**Fix:** use a cheap vision model for the `step_done` check, for example a Gemini Flash
decider, or Haiku 5.5 at $0.10/$0.50 per million tokens. It looks at the final screen before a
task reports done. Keep `local` for the risk check, or move both.

**Done when:** a done claim the final screen doesn't support gets another turn, and a test
covers it.

**OK needed:** yes. It adds about one cheap model call per task.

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

## 7. `ask` approvals time out after 60 s

**Seen:** `confirm.request` has `countdown_s=60` (`server/dispatch.py`), and the phone clamps it
to 120 s. An unanswered `ask` counts as no. That's too short when the owner steps away during a
long end-to-end task.

**Fix:** give `ask` a longer wait than safety confirms, for example 10 minutes, or wait until
answered. The time already doesn't count against the task's limit. Keep 60 s for the gate's own
risk confirms.

**Done when:** an `ask` left for 5 minutes is still waiting and works when approved.

**OK needed:** the owner should pick the wait: a fixed length, or forever.

## 8. Not enough runs to pick the limits

**Seen:** 8 runs so far. None hit the step or time limit. Finished tasks took a median of 5
steps, at most 8. The limits are now 100 steps and 600 s.

**Fix:** none yet. Re-run `freefall runs-stats ~/.freefall/android/runs-claude` once there are
50 or more runs, and set the defaults from the 95th percentile with headroom.

**OK needed:** no.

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
