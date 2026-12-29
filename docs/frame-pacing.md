# Phase 3 T3.1 — VBlank frame callback release, late-lock composition and dynamic render-ahead

Status: host-side development for `perf/phase3-frame-pacing` (baseline `f5b0b02d`).
Scope: `src/backend/tty.rs`, `src/niri.rs`, new `src/frame_pacing.rs`. No input/touch/spring
files and no Phase 1 blur/damage code are modified.

## Problem

The legacy niri TTY path submits a frame as soon as a client commit arrives and only sends
`wl_surface.frame` callbacks after the next frame has been queued (or from an estimated-VBlank
timer when there is no damage). At 120 Hz this shortens the client's usable frame budget: a
client that renders in ~4–6 ms can miss the next scanout because the compositor composed and
latched the previous frame early and releases its callback late. `NIRI_RENDER_AHEAD=1`
accumulated a second queued frame to hide missed VBlanks, but kept the early-lock cadence and
added latency even when the display was already stable.

## Design

### 1. Release frame callbacks at VBlank

For DRM/TTY outputs (outputs with a known refresh interval) the frame callback cadence is
driven by the VBlank boundary instead of frame submission:

* `Tty::on_vblank` increments `OutputState::frame_callback_sequence` once per actual VBlank
  and immediately calls `Niri::send_frame_callbacks` (before scheduling composition).
  The existing throttling in `SurfaceFrameThrottlingState` still guarantees at most one
  callback per surface per output refresh cycle.
* `Tty::render` no longer increments the sequence on `queue_frame` for these outputs, and
  `Niri::redraw` skips its trailing callback release. The no-damage/estimated-VBlank path
  keeps incrementing the sequence and releasing callbacks when its timer fires, since no
  DRM page-flip VBlank event will arrive in that case.
* `NIRI_LATE_LOCK_FRAME=0` restores the legacy cadence for A/B and rollback; winit and
  headless outputs keep the legacy cadence unconditionally.

### 2. Late-lock composition deadline timer

With callbacks released at VBlank, clients have the interval
`[T_vblank, T_next_vblank)` to render. Composition is deferred to a deadline just before the
next VBlank:

```
T_vblank (callbacks released, animation/redraw pending)
   -> arm one-shot timer for T_next_vblank - sfOffset
T_next_vblank - sfOffset (timer fires -> RedrawState::Queued)
   -> render all commits received so far, queue KMS flip
T_next_vblank (VBlank -> frame presented, callbacks released)
```

* `RedrawState::WaitingForDeadline` is a new pending state. `Niri::queue_redraw` moves an
  `Idle` paced output into it and inserts one timer token in
  `OutputState::frame_pacing.deadline_timer`. Further commits only mark the pending redraw;
  they do not redraw early. When the timer fires the state becomes `Queued` and the regular
  refresh pass renders it.
* If the estimated deadline has already passed when a commit arrives, or the clock has no
  last presentation/refresh yet, the redraw is queued immediately (no negative timers and no
  startup stall). The deadline is derived from `FrameClock::next_presentation_time()`,
  which already tracks the output refresh grid and VRR.
* `WaitingForVBlank` keeps its existing meaning while a flip is pending. `clear_scanout`,
  output removal and monitor deactivation cancel the deadline timer so no stale callback can
  fire.
* The no-damage fallback (`EstimatedVBlank` timer) still releases callbacks at the predicted
  VBlank. For paced outputs it also releases callbacks when animations remain before it
  re-queues the next redraw.

### 3. Adaptive deadline lead = compose estimate + sfOffset submit margin

The **effective deadline lead** is:

```
lead = compose_estimate + submit_margin
deadline = T_next_vblank - lead
```

* `submit_margin` is the SurfaceFlinger-style sfOffset **after composition**: the time between
  the compositor finishing `queue_frame()` and the target VBlank, so the DRM atomic page flip
  reaches the kernel early enough to latch at that VBlank. It starts at 3.0 ms, is bounded to
  **[2.5 ms, 3.5 ms]**, and a missed VBlank bumps it by 0.25 ms (up to 3.5 ms).
* `compose_estimate` tracks the measured `backend.render` duration. It rises immediately when
  composition takes longer and decays by 0.25 ms after 8 cheaper compositions, so the effective
  lead can exceed 3.5 ms when Y900 composition is heavy.
* `record_submission(compose, slack)` also checks the actual remaining time to the target
  VBlank after `backend.render`; if an already-sized lead still queued with less than
  `submit_margin` slack (late timer wakeup or long `queue_frame`), the deficit is added to the
  next compose estimate.
* The total lead is clamped to one refresh interval. If composition is so heavy that a full
  interval is needed, the deadline lands on the VBlank itself and `plan_redraw()` returns
  `Immediate`, falling back to composing right after VBlank. Deadlines closer than
  `MIN_TIMER_DELAY = 0.5 ms` also return `Immediate` instead of risking a late timer wakeup.

#### B2 regressions (2026-12-29)

1. The first T3.1 version clamped the lead itself to 3.5 ms. Y900 composition (full-screen blur
   animations) takes longer than 3.5 ms, so every frame queued after the next VBlank and the
   display dropped to one frame per two VBlanks (~55–60 fps).
2. The second version expanded the lead to `compose + 0.5 ms`, which fixed the composition
   timing but left only **0.5 ms between `queue_frame()` and the next VBlank**. Y900's atomic
   page flip does not latch that close to VBlank, so every flip slipped to the following VBlank
   and the frame rate was still ~60 fps. The 0.5 ms was mistakenly treated as the whole safety
   margin; sfOffset (2.5–3.5 ms) must be preserved **after** composition, not before it.
   Adaptive `NIRI_RENDER_AHEAD` also bypasses the deadline when active so triple buffering can
   take effect instead of waiting for a deadline timer.
3. The third version (`a623095e`) used `lead = compose + submit_margin`, but Y900's full-screen
   blur composition is ~6.8 ms and `compose + 3.0 ms submit margin >= 8.33 ms refresh`. In the
   canonical late-lock order (VBlank callbacks → client draw → compose → queue flip → VBlank)
   client draw, compose and the post-compose KMS submit margin are serialized, so one frame
   cannot fit in a refresh interval and the display still drops to one frame per two VBlanks.
   Legacy cadence fits because its client draw for the next frame overlaps the post-compose KMS
   flip wait (compose starts at VBlank using a buffer committed during the previous wait).
   A window/frame clock, client draw time and KMS submit margin cannot be reduced by changing
   the deadline timer alone. `FramePacing` therefore now **falls back to legacy cadence** per
   output when `compose_estimate + submit_margin >= refresh_interval` (before the next frame
   is scheduled) or after two consecutive missed VBlanks. The transition is tracked per frame
   with `pending_vblank_callbacks`, so the frame already queued under late-lock still releases
   its `wl_surface.frame` callbacks at VBlank, while subsequent frames increment the sequence
   and send callbacks after `queue_frame()` like the B1 cadence. The fallback is logged as
   `late-lock_over_budget` / `late-lock_missed_vblank` and stays in effect until the output is
   recreated; `NIRI_LATE_LOCK_FRAME=0` still starts directly in legacy cadence.

### 4. Dynamic `NIRI_RENDER_AHEAD` (adaptive triple buffering)

`NIRI_RENDER_AHEAD` now defaults to adaptive dynamic behavior:

* unset or `0`: off (double-buffered late-lock path).
* `1` / `adaptive`: adaptive. The policy starts **inactive**. Two consecutive VBlank sequence
  gaps (`sequence_delta > 1`) activate ahead rendering, which lets niri queue a successor frame
  while the previous flip is pending (the Smithay swapchain provides the third buffer). While
  ahead is active, `queue_redraw` bypasses the late-lock deadline so ahead slots can be issued
  and consumed; the normal late-lock path is not allowed to swallow the client's commit window.
  Once active, any sequence gap resets the stability count; `AHEAD_RELEASE_VBLANKS = 8`
  consecutive normal VBlanks (`sequence_delta == 1`) deactivate it and niri returns to the
  double-buffered late-lock path.
* `always` / `force` / `2`: legacy static ahead rendering for comparison.
* Ahead slots (`FrameSlot::Available`) are only issued and consumed while the per-output
  policy allows ahead, and still require a non-VRR SDR frame without pending color staging.
  VRR outputs never use ahead slots.

## Unit tests

Pure logic lives in `src/frame_pacing.rs`:

* adaptive offset bounds, deadline planning (future vs already-past deadline), compose-time
  pressure raising, repeated fast frames lowering with clamping, and VBlank-miss bumping;
* render-ahead policy: off/always, adaptive requiring two consecutive misses, hysteresis
  release after 8 stable VBlanks, reset on a new miss, and re-triggering;
* `niri::frame_slot_tests`: `WaitingForDeadline` is not ready, `queue_redraw` keeps it
  pending, timer transition makes it `Queued`, and `clear_scanout` cancels it.

## Environment switches

| variable | values | effect |
| --- | --- | --- |
| `NIRI_LATE_LOCK_FRAME` | `0` disables; default on (DRM outputs) | VBlank callback release + late-lock deadline timer |
| `NIRI_RENDER_AHEAD` | `0`/unset off, `1` adaptive, `always` legacy static | dynamic triple buffering |
