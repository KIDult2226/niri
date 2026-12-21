//! Retap detection for the focused text-input-v3 editor.
//!
//! The shell shows an on-screen keyboard when a text-input-v3 client gains edit focus, but many
//! toolkits do not re-request text input when the user dismisses the keyboard and taps the same
//! field again. [`TextInputRetap`] recognizes that second gesture at tap *release* so the shell
//! can re-show the keyboard without watching global pointers or guessing input coordinates.
//!
//! Only a short, non-dragging primary-touch contact or a complete left-button click qualifies.
//! Multi-finger contacts, cancelled streams, compositor grabs (overview, titlebar, move) and
//! moves past the slop cancel the candidate. The final compositor-state checks (lock, modals,
//! current edit focus) live in `Niri::finish_text_input_retap`.

use std::time::Duration;

use smithay::backend::input::TouchSlot;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};

/// Maximum tap/click duration. Longer presses are holds, not taps.
const MAX_TAP_DURATION: Duration = Duration::from_millis(500);

/// Maximum movement in logical pixels. Matches the titlebar dead zone: a drag past it is not a
/// tap even if the finger returns to the start before lifting.
const MAX_TAP_DISTANCE: f64 = 8.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Touch(TouchSlot),
    Pointer,
}

#[derive(Debug)]
struct Candidate {
    source: Source,
    /// Root surface that held focus when the gesture started.
    root: WlSurface,
    /// Whether `root` already held text-input edit focus at gesture start.
    editor_focused: bool,
    start_time: Duration,
    start_position: Point<f64, Logical>,
    last_position: Point<f64, Logical>,
    max_distance: f64,
}

impl Candidate {
    fn new(
        source: Source,
        root: WlSurface,
        editor_focused: bool,
        position: Point<f64, Logical>,
        time: Duration,
    ) -> Self {
        Self {
            source,
            root,
            editor_focused,
            start_time: time,
            start_position: position,
            last_position: position,
            max_distance: 0.,
        }
    }

    fn track(&mut self, position: Point<f64, Logical>) {
        let delta = position - self.start_position;
        let distance = (delta.x * delta.x + delta.y * delta.y).sqrt();
        self.max_distance = self.max_distance.max(distance);
        self.last_position = position;
    }

    fn finish(self, time: Duration) -> Option<RetapTap> {
        if time.saturating_sub(self.start_time) > MAX_TAP_DURATION {
            return None;
        }
        if self.max_distance > MAX_TAP_DISTANCE {
            return None;
        }
        Some(RetapTap {
            root: self.root,
            editor_focused: self.editor_focused,
            position: self.last_position,
        })
    }
}

/// A completed short tap/click on a tracked surface tree (the focused editor, or the focused
/// window before text-input activation so the activation click can seed a missing-caret anchor).
#[derive(Debug)]
pub struct RetapTap {
    pub root: WlSurface,
    pub editor_focused: bool,
    pub position: Point<f64, Logical>,
}

/// Per-seat gesture bookkeeping for text-input retaps.
#[derive(Debug, Default)]
pub struct TextInputRetap {
    candidate: Option<Candidate>,
    /// Slots that are currently down, to reject multi-finger taps.
    touch_slots: Vec<TouchSlot>,
    multi_touch: bool,
}

impl TextInputRetap {
    /// Notes a touch contact. `root` is `Some` only for the first finger and only when the
    /// compositor has not taken the stream and the contact targets the focused editor/window.
    pub fn touch_down(
        &mut self,
        slot: TouchSlot,
        root: Option<WlSurface>,
        editor_focused: bool,
        position: Point<f64, Logical>,
        time: Duration,
    ) {
        let multi = !self.touch_slots.is_empty();
        if !self.touch_slots.contains(&slot) {
            self.touch_slots.push(slot);
        }

        if multi || self.touch_slots.len() > 1 {
            self.multi_touch = true;
            self.candidate = None;
            return;
        }

        self.multi_touch = false;
        self.candidate = root
            .map(|root| Candidate::new(Source::Touch(slot), root, editor_focused, position, time));
    }

    /// Tracks finger movement so a swipe or drag is not mistaken for a tap.
    pub fn touch_motion(&mut self, slot: TouchSlot, position: Point<f64, Logical>) {
        if let Some(candidate) = &mut self.candidate {
            if candidate.source == Source::Touch(slot) {
                candidate.track(position);
            }
        }
    }

    /// Ends a touch contact, returning a tap only for a short, still, single-finger release.
    pub fn touch_up(&mut self, slot: TouchSlot, time: Duration) -> Option<RetapTap> {
        self.touch_slots.retain(|down| *down != slot);

        let candidate = match self.candidate.take() {
            Some(candidate) if candidate.source == Source::Touch(slot) => Some(candidate),
            other => {
                self.candidate = other;
                None
            }
        };

        let tap = candidate
            .filter(|_| !self.multi_touch)
            .and_then(|candidate| candidate.finish(time));

        if self.touch_slots.is_empty() {
            self.multi_touch = false;
        }
        tap
    }

    /// Notes a primary-button press. A candidate is only kept while no finger is down.
    pub fn pointer_down(
        &mut self,
        root: Option<WlSurface>,
        editor_focused: bool,
        position: Point<f64, Logical>,
        time: Duration,
    ) {
        if !self.touch_slots.is_empty() {
            self.candidate = None;
            return;
        }
        self.multi_touch = false;
        self.candidate =
            root.map(|root| Candidate::new(Source::Pointer, root, editor_focused, position, time));
    }

    /// Tracks pointer movement while the primary button is held.
    pub fn pointer_motion(&mut self, position: Point<f64, Logical>) {
        if let Some(candidate) = &mut self.candidate {
            if candidate.source == Source::Pointer {
                candidate.track(position);
            }
        }
    }

    /// Ends a primary-button click, returning a tap only for a short click without a drag.
    pub fn pointer_up(&mut self, time: Duration) -> Option<RetapTap> {
        match self.candidate.take() {
            Some(candidate) if candidate.source == Source::Pointer => candidate.finish(time),
            other => {
                self.candidate = other;
                None
            }
        }
    }

    /// Drops the pending candidate (focus change, lock, modal, compositor grab).
    pub fn cancel(&mut self) {
        self.candidate = None;
    }

    /// Drops everything, including touch slots (a cancelled or stolen touch stream).
    pub fn cancel_touch(&mut self) {
        self.candidate = None;
        self.touch_slots.clear();
        self.multi_touch = false;
    }
}
