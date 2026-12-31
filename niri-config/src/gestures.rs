use knuffel::errors::DecodeError;

use crate::binds::Action;
use crate::utils::{expect_only_children, MergeWith};
use crate::FloatOrInt;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Gestures {
    pub dnd_edge_view_scroll: DndEdgeViewScroll,
    pub dnd_edge_workspace_switch: DndEdgeWorkspaceSwitch,
    pub hot_corners: HotCorners,
    pub touchscreen_swipe: TouchscreenSwipe,
    pub touchscreen_edge_swipe: TouchscreenEdgeSwipe,
    pub touchscreen_corner_swipe: TouchscreenCornerSwipe,
    /// Width of the reserved border hot zone for single-finger edge/corner swipes,
    /// in logical pixels.
    ///
    /// `None` keeps the legacy 48px passive behavior for configs that omit the field.
    /// `Some(0)` disables edge/corner recognition while keeping configured bindings.
    pub touchscreen_edge_zone_width: Option<EdgeZoneWidth>,
    /// Visualize touch points on screen (translucent dots that follow the
    /// fingers). Meant for demo videos and debugging gestures; off by default.
    pub show_touch_points: ShowTouchPoints,
    /// Log every touch gesture event (finger down/up/motion with slots and
    /// timestamps, recognition decisions, dispatched actions) at info level
    /// with a `gesture-debug:` prefix. Meant for debugging gesture issues
    /// remotely; off by default.
    pub debug_log: bool,
    /// App IDs that receive 3/4/5-finger touch passthrough instead of Niri's
    /// system gestures when fullscreen (case-insensitive, optional `.desktop`
    /// suffix stripped). Empty by default: Niri handles gestures in fullscreen
    /// for all apps unless explicitly listed here.
    pub fullscreen_passthrough_apps: Vec<String>,
}

#[derive(knuffel::Decode, Debug, Default, Clone, PartialEq)]
pub struct GesturesPart {
    #[knuffel(child)]
    pub dnd_edge_view_scroll: Option<DndEdgeViewScrollPart>,
    #[knuffel(child)]
    pub dnd_edge_workspace_switch: Option<DndEdgeWorkspaceSwitchPart>,
    #[knuffel(child)]
    pub hot_corners: Option<HotCorners>,
    #[knuffel(child)]
    pub touchscreen_swipe: Option<TouchscreenSwipePart>,
    #[knuffel(child)]
    pub touchscreen_edge_swipe: Option<TouchscreenEdgeSwipePart>,
    #[knuffel(child)]
    pub touchscreen_corner_swipe: Option<TouchscreenCornerSwipePart>,
    #[knuffel(child, unwrap(argument))]
    pub touchscreen_edge_zone_width: Option<EdgeZoneWidth>,
    #[knuffel(child, unwrap(argument))]
    pub show_touch_points: Option<ShowTouchPoints>,
    #[knuffel(child)]
    pub debug_log: bool,
    #[knuffel(children(name = "fullscreen-passthrough-app"), unwrap(argument))]
    pub fullscreen_passthrough_apps: Vec<String>,
    /// Legacy directive from the old "exempt from passthrough" semantics.
    /// Accepted so existing configs still parse, but intentionally ignored:
    /// with Niri's new default those apps keep Niri handling their gestures.
    #[knuffel(children(name = "fullscreen-passthrough-exempt-app"), unwrap(argument))]
    pub legacy_fullscreen_passthrough_exempt_apps: Vec<String>,
}

impl MergeWith<GesturesPart> for Gestures {
    fn merge_with(&mut self, part: &GesturesPart) {
        merge!(
            (self, part),
            dnd_edge_view_scroll,
            dnd_edge_workspace_switch,
            touchscreen_swipe,
            touchscreen_edge_swipe,
            touchscreen_corner_swipe,
        );
        merge_clone!((self, part), hot_corners);
        if let Some(width) = part.touchscreen_edge_zone_width {
            self.touchscreen_edge_zone_width = Some(width);
        }
        if let Some(show_touch_points) = part.show_touch_points {
            self.show_touch_points = show_touch_points;
        }
        if part.debug_log {
            self.debug_log = true;
        }
        if !part.fullscreen_passthrough_apps.is_empty() {
            let mut apps = Vec::new();
            for app in &part.fullscreen_passthrough_apps {
                let normalized = app.trim().to_string();
                if !normalized.is_empty()
                    && !apps
                        .iter()
                        .any(|existing: &String| existing.eq_ignore_ascii_case(&normalized))
                {
                    apps.push(normalized);
                }
            }
            self.fullscreen_passthrough_apps = apps;
        }
    }
}

/// Width in logical pixels of the reserved border hot zone for single-finger
/// edge/corner swipe gestures, from `gestures { touchscreen-edge-zone-width N }`.
///
/// The value is an integer from 0 through 48. Omitting the field leaves it
/// unset (`None`), which preserves the legacy 48px passive edge behavior.
/// An explicit 0 disables edge/corner recognition while leaving configured
/// bindings and other gestures untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeZoneWidth(pub u8);

impl Default for EdgeZoneWidth {
    fn default() -> Self {
        Self(48)
    }
}

impl<S: knuffel::traits::ErrorSpan> knuffel::DecodeScalar<S> for EdgeZoneWidth {
    fn type_check(
        type_name: &Option<knuffel::span::Spanned<knuffel::ast::TypeName, S>>,
        ctx: &mut knuffel::decode::Context<S>,
    ) {
        if let Some(type_name) = &type_name {
            ctx.emit_error(DecodeError::unexpected(
                type_name,
                "type name",
                "no type name expected for this node",
            ));
        }
    }

    fn raw_decode(
        val: &knuffel::span::Spanned<knuffel::ast::Literal, S>,
        ctx: &mut knuffel::decode::Context<S>,
    ) -> Result<Self, DecodeError<S>> {
        match &**val {
            knuffel::ast::Literal::Int(ref value) => match value.try_into() {
                Ok(v) if (0..=48).contains(&v) => Ok(Self(v)),
                Ok(_) => {
                    ctx.emit_error(DecodeError::conversion(
                        val,
                        "touchscreen-edge-zone-width must be between 0 and 48",
                    ));
                    Ok(Self::default())
                }
                Err(e) => {
                    ctx.emit_error(DecodeError::conversion(val, e));
                    Ok(Self::default())
                }
            },
            _ => {
                ctx.emit_error(DecodeError::unsupported(
                    val,
                    "Unsupported value, only whole numbers are recognized",
                ));
                Ok(Self::default())
            }
        }
    }
}

/// Touch point visualization mode.
///
/// ```kdl
/// gestures {
///     show-touch-points "all"       // every finger gets a dot
///     show-touch-points "gestures"  // dots only while enough fingers are
///                                   // down for a gesture (3/4-finger
///                                   // swipes, taps)
/// }
/// ```
#[derive(knuffel::DecodeScalar, Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ShowTouchPoints {
    #[default]
    Off,
    /// Every touch point gets a dot.
    All,
    /// Dots appear only while at least `touchscreen-swipe.fingers` slots are
    /// down — the touches that can drive (or already are) a gesture.
    Gestures,
}

/// What a quick horizontal touchscreen swipe does.
///
/// ```kdl
/// gestures {
///     touchscreen-swipe {
///         horizontal-swipe "move-view"       // animated view scroll (default)
///         horizontal-swipe "resize-column"   // resize the focused window's
///                                           // width, tracking the fingers
///     }
/// }
/// ```
#[derive(knuffel::DecodeScalar, Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum HorizontalSwipe {
    #[default]
    MoveView,
    /// The swipe tracks the focused window's width 1:1: dragging right widens
    /// (tiled: the focused column; floating: the focused window), the width
    /// stays where the fingers left it.
    ResizeColumn,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DndEdgeViewScroll {
    pub trigger_width: f64,
    pub delay_ms: u16,
    pub max_speed: f64,
}

impl Default for DndEdgeViewScroll {
    fn default() -> Self {
        Self {
            trigger_width: 30., // Taken from GTK 4.
            delay_ms: 100,
            max_speed: 1500.,
        }
    }
}

#[derive(knuffel::Decode, Debug, Clone, Copy, PartialEq)]
pub struct DndEdgeViewScrollPart {
    #[knuffel(child, unwrap(argument))]
    pub trigger_width: Option<FloatOrInt<0, 65535>>,
    #[knuffel(child, unwrap(argument))]
    pub delay_ms: Option<u16>,
    #[knuffel(child, unwrap(argument))]
    pub max_speed: Option<FloatOrInt<0, 1_000_000>>,
}

impl MergeWith<DndEdgeViewScrollPart> for DndEdgeViewScroll {
    fn merge_with(&mut self, part: &DndEdgeViewScrollPart) {
        merge!((self, part), trigger_width, max_speed);
        merge_clone!((self, part), delay_ms);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DndEdgeWorkspaceSwitch {
    pub trigger_height: f64,
    pub delay_ms: u16,
    pub max_speed: f64,
}

impl Default for DndEdgeWorkspaceSwitch {
    fn default() -> Self {
        Self {
            trigger_height: 50.,
            delay_ms: 100,
            max_speed: 1500.,
        }
    }
}

#[derive(knuffel::Decode, Debug, Clone, Copy, PartialEq)]
pub struct DndEdgeWorkspaceSwitchPart {
    #[knuffel(child, unwrap(argument))]
    pub trigger_height: Option<FloatOrInt<0, 65535>>,
    #[knuffel(child, unwrap(argument))]
    pub delay_ms: Option<u16>,
    #[knuffel(child, unwrap(argument))]
    pub max_speed: Option<FloatOrInt<0, 1_000_000>>,
}

impl MergeWith<DndEdgeWorkspaceSwitchPart> for DndEdgeWorkspaceSwitch {
    fn merge_with(&mut self, part: &DndEdgeWorkspaceSwitchPart) {
        merge!((self, part), trigger_height, max_speed);
        merge_clone!((self, part), delay_ms);
    }
}

#[derive(knuffel::Decode, Debug, Default, Clone, Copy, PartialEq)]
pub struct HotCorners {
    #[knuffel(child)]
    pub off: bool,
    #[knuffel(child)]
    pub top_left: bool,
    #[knuffel(child)]
    pub top_right: bool,
    #[knuffel(child)]
    pub bottom_left: bool,
    #[knuffel(child)]
    pub bottom_right: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TouchscreenSwipe {
    pub off: bool,
    pub fingers: u8,
    /// What a quick horizontal swipe does: move the view (animated scroll,
    /// default) or resize the focused window's width, tracking the fingers.
    pub horizontal_swipe: HorizontalSwipe,
    /// Action performed on a quick multi-finger tap: all fingers down and up
    /// within a short window, without enough movement to become a swipe.
    pub tap: Option<Action>,
    /// Action for taps with more fingers than `fingers` (4 by default);
    /// overrides `tap` for those.
    pub tap_more: Option<Action>,
    /// Discrete action for a vertical swipe with more fingers than `fingers`
    /// (downward; 4 by default). When unset, such swipes drive the workspace
    /// carousel.
    pub swipe_more_down: Option<Action>,
    /// Discrete action for a vertical swipe with more fingers than `fingers`
    /// (upward; 4 by default). When unset, such swipes drive the workspace
    /// carousel.
    pub swipe_more_up: Option<Action>,
    /// Discrete action for a horizontal swipe with more fingers than `fingers`
    /// (leftward; 4 by default). When unset, such swipes keep the base
    /// horizontal-swipe behavior (move-view or resize-column).
    pub swipe_more_left: Option<Action>,
    /// Discrete action for a horizontal swipe with more fingers than `fingers`
    /// (rightward; 4 by default). When unset, such swipes keep the base
    /// horizontal-swipe behavior (move-view or resize-column).
    pub swipe_more_right: Option<Action>,
    /// Discrete actions for held swipes: fingers resting still for a moment
    /// before moving past the swipe threshold. A direction left unset falls
    /// back to the animated swipe for that direction.
    pub hold: TouchscreenSwipeHold,
}

impl Default for TouchscreenSwipe {
    fn default() -> Self {
        Self {
            off: false,
            fingers: 3,
            horizontal_swipe: HorizontalSwipe::default(),
            tap: Some(Action::MaximizeColumn),
            tap_more: None,
            swipe_more_down: None,
            swipe_more_up: None,
            swipe_more_left: None,
            swipe_more_right: None,
            hold: TouchscreenSwipeHold::default(),
        }
    }
}

/// The base finger count for touchscreen swipe gestures: 3 or 4.
///
/// A newtype so the parser can reject anything else at decode time: below 3
/// clashes with standard touchscreen behavior, and above 4 the second
/// gesture tier (`tap-more`, `swipe-more-*`) needs more fingers than one
/// hand comfortably provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FingerCount(pub u8);

impl Default for FingerCount {
    fn default() -> Self {
        Self(3)
    }
}

impl MergeWith<FingerCount> for u8 {
    fn merge_with(&mut self, part: &FingerCount) {
        *self = part.0;
    }
}

impl<S: knuffel::traits::ErrorSpan> knuffel::DecodeScalar<S> for FingerCount {
    fn type_check(
        type_name: &Option<knuffel::span::Spanned<knuffel::ast::TypeName, S>>,
        ctx: &mut knuffel::decode::Context<S>,
    ) {
        if let Some(type_name) = &type_name {
            ctx.emit_error(DecodeError::unexpected(
                type_name,
                "type name",
                "no type name expected for this node",
            ));
        }
    }

    fn raw_decode(
        val: &knuffel::span::Spanned<knuffel::ast::Literal, S>,
        ctx: &mut knuffel::decode::Context<S>,
    ) -> Result<Self, DecodeError<S>> {
        match &**val {
            knuffel::ast::Literal::Int(ref value) => match value.try_into() {
                Ok(v) if (3..=4).contains(&v) => Ok(Self(v)),
                Ok(_) => {
                    ctx.emit_error(DecodeError::conversion(val, "fingers must be 3 or 4"));
                    Ok(Self::default())
                }
                Err(e) => {
                    ctx.emit_error(DecodeError::conversion(val, e));
                    Ok(Self::default())
                }
            },
            _ => {
                ctx.emit_error(DecodeError::unsupported(
                    val,
                    "Unsupported value, only whole numbers are recognized",
                ));
                Ok(Self::default())
            }
        }
    }
}

#[derive(knuffel::Decode, Debug, Default, Clone, PartialEq)]
pub struct TouchscreenSwipePart {
    #[knuffel(child)]
    pub off: bool,
    #[knuffel(child, unwrap(argument))]
    pub fingers: Option<FingerCount>,
    #[knuffel(child, unwrap(argument))]
    pub horizontal_swipe: Option<HorizontalSwipe>,
    #[knuffel(child)]
    pub tap: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub tap_more: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub swipe_more_down: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub swipe_more_up: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub swipe_more_left: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub swipe_more_right: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub hold: Option<TouchscreenSwipeHoldPart>,
}

impl MergeWith<TouchscreenSwipePart> for TouchscreenSwipe {
    fn merge_with(&mut self, part: &TouchscreenSwipePart) {
        if part.off {
            self.off = true;
        }
        merge!((self, part), fingers);
        if let Some(horizontal_swipe) = part.horizontal_swipe {
            self.horizontal_swipe = horizontal_swipe;
        }
        if let Some(tap) = &part.tap {
            self.tap = Some(tap.action.clone());
        }
        if let Some(tap_more) = &part.tap_more {
            self.tap_more = Some(tap_more.action.clone());
        }
        if let Some(a) = &part.swipe_more_down {
            self.swipe_more_down = Some(a.action.clone());
        }
        if let Some(a) = &part.swipe_more_up {
            self.swipe_more_up = Some(a.action.clone());
        }
        if let Some(a) = &part.swipe_more_left {
            self.swipe_more_left = Some(a.action.clone());
        }
        if let Some(a) = &part.swipe_more_right {
            self.swipe_more_right = Some(a.action.clone());
        }
        if let Some(hold) = &part.hold {
            self.hold.merge_with(hold);
        }
    }
}

/// Discrete actions for "hold then swipe" touchscreen gestures: the fingers
/// rest still for a moment (about 400ms) before moving past the swipe
/// threshold, then the dominant swipe direction picks the action. Quick
/// swipes are unaffected — they keep driving the animated view scroll /
/// workspace carousel.
///
/// ```kdl
/// gestures {
///     touchscreen-swipe {
///         hold {
///             left { move-column-left; }
///             right { move-column-right; }
///             up { move-window-to-workspace-up; }
///             down { move-window-to-workspace-down; }
///         }
///     }
/// }
/// ```
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TouchscreenSwipeHold {
    /// Action for a held swipe whose dominant movement is to the left.
    pub left: Option<Action>,
    /// Action for a held swipe whose dominant movement is to the right.
    pub right: Option<Action>,
    /// Action for a held swipe whose dominant movement is upward.
    pub up: Option<Action>,
    /// Action for a held swipe whose dominant movement is downward.
    pub down: Option<Action>,
}

#[derive(knuffel::Decode, Debug, Default, Clone, PartialEq)]
pub struct TouchscreenSwipeHoldPart {
    #[knuffel(child)]
    pub left: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub right: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub up: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub down: Option<TouchscreenTap>,
}

impl MergeWith<TouchscreenSwipeHoldPart> for TouchscreenSwipeHold {
    fn merge_with(&mut self, part: &TouchscreenSwipeHoldPart) {
        if let Some(a) = &part.left {
            self.left = Some(a.action.clone());
        }
        if let Some(a) = &part.right {
            self.right = Some(a.action.clone());
        }
        if let Some(a) = &part.up {
            self.up = Some(a.action.clone());
        }
        if let Some(a) = &part.down {
            self.down = Some(a.action.clone());
        }
    }
}

/// Action bound to the touchscreen tap gesture, e.g. `tap { maximize-column; }`.
#[derive(Debug, Clone, PartialEq)]
pub struct TouchscreenTap {
    pub action: Action,
}

impl<S> knuffel::Decode<S> for TouchscreenTap
where
    S: knuffel::traits::ErrorSpan,
{
    fn decode_node(
        node: &knuffel::ast::SpannedNode<S>,
        ctx: &mut knuffel::decode::Context<S>,
    ) -> Result<Self, DecodeError<S>> {
        expect_only_children(node, ctx);

        let mut children = node.children();
        let Some(child) = children.next() else {
            return Err(DecodeError::missing(node, "expected an action node"));
        };
        for unwanted_child in children {
            ctx.emit_error(DecodeError::unexpected(
                unwanted_child,
                "node",
                "only one action is allowed",
            ));
        }

        let action = <Action as knuffel::Decode<S>>::decode_node(child, ctx)?;
        Ok(Self { action })
    }
}

/// Actions for single-finger swipes that start within ~48 logical pixels of
/// a screen edge and move inward past a threshold. Unbound directions are
/// inert: touches in the edge strip keep delivering to surfaces (plain taps
/// and drags work) until the trigger distance is crossed.
///
/// The bottom edge can instead drive the Overview continuously (see
/// `continuous-overview`), so the finger pulls the overview open in step with
/// its travel and can drag it back to cancel.
///
/// ```kdl
/// gestures {
///     touchscreen-edge-swipe {
///         bottom { toggle-overview; }
///         top { spawn-sh "panel-toggle"; }
///         continuous-overview #true
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct TouchscreenEdgeSwipe {
    /// Swipe up from the bottom edge.
    pub bottom: Option<Action>,
    /// Swipe down from the top edge.
    pub top: Option<Action>,
    /// Swipe right from the left edge.
    pub left: Option<Action>,
    /// Swipe left from the right edge.
    pub right: Option<Action>,
    /// Drive the Overview continuously from a bottom-edge swipe instead of firing
    /// `bottom` once past the threshold. Only applies while `bottom` is unbound or
    /// bound to `toggle-overview`; any other action keeps the discrete trigger.
    pub continuous_overview: bool,
}

impl Default for TouchscreenEdgeSwipe {
    fn default() -> Self {
        Self {
            bottom: None,
            top: None,
            left: None,
            right: None,
            continuous_overview: true,
        }
    }
}

impl TouchscreenEdgeSwipe {
    /// Whether any direction has an action bound.
    pub fn any_bound(&self) -> bool {
        self.bottom.is_some() || self.top.is_some() || self.left.is_some() || self.right.is_some()
    }
}

#[derive(knuffel::Decode, Debug, Default, Clone, PartialEq)]
pub struct TouchscreenEdgeSwipePart {
    #[knuffel(child)]
    pub bottom: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub top: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub left: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub right: Option<TouchscreenTap>,
    #[knuffel(child, unwrap(argument), default)]
    pub continuous_overview: Option<bool>,
}

impl MergeWith<TouchscreenEdgeSwipePart> for TouchscreenEdgeSwipe {
    fn merge_with(&mut self, part: &TouchscreenEdgeSwipePart) {
        if let Some(a) = &part.bottom {
            self.bottom = Some(a.action.clone());
        }
        if let Some(a) = &part.top {
            self.top = Some(a.action.clone());
        }
        if let Some(a) = &part.left {
            self.left = Some(a.action.clone());
        }
        if let Some(a) = &part.right {
            self.right = Some(a.action.clone());
        }
        if let Some(v) = part.continuous_overview {
            self.continuous_overview = v;
        }
    }
}

/// Actions for single-finger diagonal swipes that start within the corner
/// zone where two edge zones meet (a ~48 logical pixel square) and move
/// inward on both axes. Mostly-straight swipes that start in a corner zone
/// deliberately trigger nothing, so the adjacent edges stay usable up to the
/// corner.
///
/// ```kdl
/// gestures {
///     touchscreen-corner-swipe {
///         top-left { focus-column-left; }
///         bottom-right { focus-window-down; }
///     }
/// }
/// ```
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TouchscreenCornerSwipe {
    /// Diagonal swipe down and right from the top-left corner.
    pub top_left: Option<Action>,
    /// Diagonal swipe down and left from the top-right corner.
    pub top_right: Option<Action>,
    /// Diagonal swipe up and right from the bottom-left corner.
    pub bottom_left: Option<Action>,
    /// Diagonal swipe up and left from the bottom-right corner.
    pub bottom_right: Option<Action>,
}

impl TouchscreenCornerSwipe {
    /// Whether any corner has an action bound.
    pub fn any_bound(&self) -> bool {
        self.top_left.is_some()
            || self.top_right.is_some()
            || self.bottom_left.is_some()
            || self.bottom_right.is_some()
    }
}

#[derive(knuffel::Decode, Debug, Default, Clone, PartialEq)]
pub struct TouchscreenCornerSwipePart {
    #[knuffel(child)]
    pub top_left: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub top_right: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub bottom_left: Option<TouchscreenTap>,
    #[knuffel(child)]
    pub bottom_right: Option<TouchscreenTap>,
}

impl MergeWith<TouchscreenCornerSwipePart> for TouchscreenCornerSwipe {
    fn merge_with(&mut self, part: &TouchscreenCornerSwipePart) {
        if let Some(a) = &part.top_left {
            self.top_left = Some(a.action.clone());
        }
        if let Some(a) = &part.top_right {
            self.top_right = Some(a.action.clone());
        }
        if let Some(a) = &part.bottom_left {
            self.bottom_left = Some(a.action.clone());
        }
        if let Some(a) = &part.bottom_right {
            self.bottom_right = Some(a.action.clone());
        }
    }
}
