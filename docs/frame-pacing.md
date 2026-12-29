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

### 3. Adaptive deadline lead (nominal sfOffset 2.5–3.5 ms, extended by measured cost)

The deadline lead starts at the SurfaceFlinger-style 3.0 ms base offset and never goes below
2.5 ms. The nominal base range is 2.5–3.5 ms, but the **effective lead may grow above 3.5 ms up
to the output's refresh interval** when measured composition time requires it:

* `record_composition(duration)`: if `duration + 0.5 ms safety margin > lead`, raise the lead
  immediately to cover it (clamped to [2.5 ms, refresh interval]) and reset the stability
  counter. If the margin is comfortably covered (`required + 1.0 ms <= lead`) for 8 consecutive
  submitted frames, lower the lead by 0.25 ms towards 2.5 ms, giving clients slightly more
  time. Otherwise hold and reset the counter. This is asymmetric (fast reaction to pressure,
  slow relaxation) to avoid oscillation.
* `note_vblank_missed()`: a DRM sequence gap bumps the lead by 0.25 ms (clamped to the refresh
  interval) as extra headroom and resets stability.
* If composition is so heavy that the lead reaches a full refresh interval, the deadline lands
  on the VBlank itself and `plan_redraw` returns immediate, which falls back to composing
  immediately after VBlank rather than missing every other frame.

#### B2 regression fix (2026-12-29)

The first T3.1 version clamped the lead to 3.5 ms. Y900 composition (full-screen blur animations)
takes longer than 3.5 ms, so every frame queued after the next VBlank and the display dropped to
one frame per two VBlanks (~55–60 fps). The lead now expands to cover measured composition time,
and adaptive `NIRI_RENDER_AHEAD` bypasses the deadline when active so triple buffering can
actually take effect instead of waiting for a deadline timer.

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
