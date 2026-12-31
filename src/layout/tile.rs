use core::f64;
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use niri_config::utils::MergeWith as _;
use niri_config::{Color, CornerRadius, GradientInterpolation};
use niri_ipc::WindowLayout;
use smithay::backend::renderer::element::utils::RescaleRenderElement;
use smithay::backend::renderer::element::{Element, Kind};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::utils::{Logical, Point, Rectangle, Scale, Size};

use super::focus_ring::{FocusRing, FocusRingRenderElement};
use super::opening_window::{OpenAnimation, OpeningWindowRenderElement};
use super::shadow::Shadow;
use super::{
    HitType, LayoutElement, LayoutElementRenderElement, LayoutElementRenderSnapshot, Options,
    SizeFrac, TouchCloseState, TouchGesturePreviewKind, RESIZE_ANIMATION_THRESHOLD,
};
use crate::animation::{Animation, Clock};
use crate::layout::resize_handle::{ResizeHandle, GRIP_RADIUS};
use crate::layout::ssd_titlebar::{self, SsdButton, SsdHit, SsdTitlebarState};
use crate::layout::SizingMode;
use crate::niri_render_elements;
use crate::render_helpers::background_effect::BackgroundEffectElement;
use crate::render_helpers::border::BorderRenderElement;
use crate::render_helpers::clipped_surface::{ClippedSurfaceRenderElement, RoundedCornerDamage};
use crate::render_helpers::damage::ExtraDamage;
use crate::render_helpers::offscreen::{OffscreenBuffer, OffscreenRenderElement};
use crate::render_helpers::renderer::NiriRenderer;
use crate::render_helpers::resize::ResizeRenderElement;
use crate::render_helpers::shadow::ShadowRenderElement;
use crate::render_helpers::snapshot::RenderSnapshot;
use crate::render_helpers::solid_color::{SolidColorBuffer, SolidColorRenderElement};
use crate::render_helpers::xray::{Xray, XrayPos};
use crate::render_helpers::{RenderCtx, RenderTarget};
use crate::utils::transaction::Transaction;
use crate::utils::{
    baba_is_float_offset, round_logical_in_physical, round_logical_in_physical_max1,
};

/// Hard safety timeout for a shell launch placeholder: if the shell never reports that its
/// card reached the window rect, reveal the window instead of keeping it invisible forever.
const PLACEHOLDER_LAUNCH_TIMEOUT: Duration = Duration::from_millis(1500);

/// Safety timeout for a committed touch-close preview: if the client ignores `close`
/// and never unmaps, smoothly animate the tile back instead of leaving it shrunk forever.
const TOUCH_CLOSE_COMMIT_TIMEOUT: Duration = Duration::from_millis(700);

/// Focus border/ring color transition; respects the global animation slowdown and off switch.
const FOCUS_ANIMATION_MS: u32 = 160;

/// Toplevel window with decorations.
#[derive(Debug)]
pub struct Tile<W: LayoutElement> {
    /// The toplevel window itself.
    window: W,

    /// The border around the window.
    border: FocusRing,

    /// The focus ring around the window.
    focus_ring: FocusRing,

    /// The shadow around the window.
    shadow: Shadow,

    /// This tile's current sizing mode.
    ///
    /// This will update only when the `window` actually goes maximized or fullscreen, rather than
    /// right away, to avoid black backdrop flicker before the window has had a chance to resize.
    sizing_mode: SizingMode,

    /// The backdrop for fullscreen windows.
    fullscreen_backdrop: SolidColorBuffer,

    /// Whether the tile should float upon unfullscreening.
    pub(super) restore_to_floating: bool,

    /// The size that the window should assume when going floating.
    ///
    /// This is generally the last size the window had when it was floating. It can be unknown if
    /// the window starts out in the tiling layout or fullscreen.
    pub(super) floating_window_size: Option<Size<i32, Logical>>,

    /// The position that the tile should assume when going floating, relative to the floating
    /// space working area.
    ///
    /// This is generally the last position the tile had when it was floating. It can be unknown if
    /// the window starts out in the tiling layout.
    pub(super) floating_pos: Option<Point<f64, SizeFrac>>,

    /// Currently selected preset width index when this tile is floating.
    pub(super) floating_preset_width_idx: Option<usize>,

    /// Currently selected preset height index when this tile is floating.
    pub(super) floating_preset_height_idx: Option<usize>,

    /// The animation upon opening a window.
    open_animation: Option<OpenAnimation>,
    /// Launch point captured for the opening animation, in output-local logical
    /// coordinates. Kept after the animation ends so the close animation can return there.
    open_origin: Option<Point<f64, Logical>>,
    /// Logical icon size of the launch source (defaults to 48px).
    open_icon_size: f64,

    /// The animation of the window resizing.
    resize_animation: Option<ResizeAnimation>,

    /// The animation of a tile visually moving horizontally.
    move_x_animation: Option<MoveAnimation>,

    /// The animation of a tile visually moving vertically.
    move_y_animation: Option<MoveAnimation>,

    /// The animation of the tile's opacity.
    pub(super) alpha_animation: Option<AlphaAnimation>,

    /// Whether this tile was active in the last update, and its transition progress.
    focus_initialized: bool,
    focus_active: bool,
    focus_progress: f64,
    focus_animation: Option<Animation>,

    /// Active touchscreen action preview (four-finger down / pinch).
    touch_gesture_preview: Option<TouchGesturePreviewKind>,
    /// Progress of the active touchscreen action preview, 0..=1.
    touch_gesture_progress: f64,
    /// Opacity multiplier while previewing a touchscreen action.
    touch_gesture_alpha: f64,
    /// Scale multiplier while previewing a touchscreen action.
    touch_gesture_scale: f64,
    /// Visual offset while previewing a touchscreen action.
    touch_gesture_offset: Point<f64, Logical>,
    /// Normalized anchor pivot (0..=1 of tile size) for pinch-to-close scaling.
    touch_gesture_pivot_frac: Point<f64, Logical>,
    /// Finger centroid translation since pinch-to-close engaged.
    touch_gesture_drag_delta: Point<f64, Logical>,
    /// Animation returning a cancelled preview to rest.
    touch_gesture_anim: Option<Animation>,
    /// Offscreen buffer used to scale/fade a tile smoothly during touch gesture previews.
    touch_gesture_offscreen: OffscreenBuffer,
    /// Deadline after committing a close gesture while waiting for the client to unmap.
    touch_gesture_commit_deadline: Option<Instant>,

    /// Offset during the initial interactive move rubberband.
    pub(super) interactive_move_offset: Point<f64, Logical>,

    /// Temporary upward visual translation in logical pixels (keyboard avoidance).
    ///
    /// Owned by `Layout::window_lift`; excluded from layout positions and IPC geometry.
    temporary_lift_y: f64,

    /// Snapshot of the last render for use in the close animation.
    unmap_snapshot: Option<TileRenderSnapshot>,
    pub(super) minimize_animation_hidden: bool,

    /// While set and unexpired, the tile must contribute zero render elements.
    ///
    /// A shell launch card is growing from the app icon to this window's final rect. The real
    /// window (surface, border, shadow, blur, SSD titlebar, focus ring) must not be visible
    /// behind the smaller card, so it is hidden until the shell sends
    /// `FinishLaunchPlaceholder` or the safety timeout expires.
    placeholder_hidden_until: Cell<Option<Instant>>,

    /// Extra damage for clipped surface corner radius changes.
    rounded_corner_damage: RoundedCornerDamage,

    /// Compositor-drawn titlebar, when the window rule opts in.
    ssd: Option<SsdTitlebarState>,

    /// Corner grip under a finger, drawn highlighted. Owned by the input layer so the tile
    /// can render through `&self`.
    resize_handle_press: Cell<Option<super::resize_handle::ResizeHandle>>,

    /// Whether corner grips should be drawn this frame (set by `Layout::update_render_elements`).
    resize_handles_visible: Cell<bool>,

    /// The view size for the tile's workspace.
    ///
    /// Used as the fullscreen target size.
    view_size: Size<f64, Logical>,

    /// Scale of the output the tile is on (and rounds its sizes to).
    scale: f64,

    /// Clock for driving animations.
    pub(super) clock: Clock,

    /// Configurable properties of the layout.
    pub(super) options: Rc<Options>,
}

niri_render_elements! {
    TileRenderElement<R> => {
        LayoutElement = LayoutElementRenderElement<R>,
        FocusRing = FocusRingRenderElement,
        SolidColor = SolidColorRenderElement,
        Opening = OpeningWindowRenderElement,
        Resize = ResizeRenderElement,
        Border = BorderRenderElement,
        Shadow = ShadowRenderElement,
        ClippedSurface = ClippedSurfaceRenderElement<R>,
        Offscreen = OffscreenRenderElement,
        RescaledOffscreen = RescaleRenderElement<OffscreenRenderElement>,
        ExtraDamage = ExtraDamage,
        BackgroundEffect = BackgroundEffectElement,
        SsdTitlebar = crate::render_helpers::primary_gpu_texture::PrimaryGpuTextureRenderElement,
    }
}

pub type TileRenderSnapshot =
    RenderSnapshot<TileRenderElement<GlesRenderer>, TileRenderElement<GlesRenderer>>;

#[derive(Debug)]
struct ResizeAnimation {
    anim: Animation,
    size_from: Size<f64, Logical>,
    snapshot: LayoutElementRenderSnapshot,
    offscreen: OffscreenBuffer,
    tile_size_from: Size<f64, Logical>,
    // If the resize involved the fullscreen state at some point, this is the progress toward the
    // fullscreen state. Used for things like fullscreen backdrop alpha.
    //
    // Note that this can be set even if this specific resize is between two non-fullscreen states,
    // for example when issuing a new resize during an unfullscreen resize.
    fullscreen_progress: Option<Animation>,
    // Similar to above but for fullscreen-or-maximized.
    expanded_progress: Option<Animation>,
}

#[derive(Debug)]
struct MoveAnimation {
    anim: Animation,
    from: f64,
    /// Whether this animation is for moving the tile between workspaces.
    ///
    /// Controls whether the tile is rendered uncropped and above others.
    is_between_workspaces: bool,
}

#[derive(Debug)]
pub(super) struct AlphaAnimation {
    pub(super) anim: Animation,
    /// Whether the animation should persist after it's done.
    ///
    /// This is used by things like interactive move which need to animate alpha to
    /// semitransparent, then hold it at semitransparent for a while, until the operation
    /// completes.
    pub(super) hold_after_done: bool,
    offscreen: OffscreenBuffer,
}

impl<W: LayoutElement> Tile<W> {
    pub fn new(
        window: W,
        view_size: Size<f64, Logical>,
        scale: f64,
        clock: Clock,
        options: Rc<Options>,
    ) -> Self {
        let rules = window.rules();
        let border_config = options.layout.border.merged_with(&rules.border);
        let focus_ring_config = options.layout.focus_ring.merged_with(&rules.focus_ring);
        let shadow_config = options.layout.shadow.merged_with(&rules.shadow);
        let sizing_mode = window.sizing_mode();
        let fullscreen_backdrop_color = options.layout.fullscreen_backdrop_color;

        let ssd = if rules.ssd_titlebar == Some(true) {
            let mut title = String::new();
            window.with_title(&mut |t| {
                title.clear();
                title.push_str(t);
            });
            Some(SsdTitlebarState::new(
                clock.clone(),
                Rc::new(options.layout.ssd_titlebar.clone()),
                title,
                false,
                window.is_urgent(),
                sizing_mode.is_maximized_state(),
            ))
        } else {
            None
        };

        Self {
            window,
            border: FocusRing::new(border_config.into()),
            focus_ring: FocusRing::new(focus_ring_config),
            shadow: Shadow::new(shadow_config),
            sizing_mode,
            fullscreen_backdrop: SolidColorBuffer::new((0., 0.), fullscreen_backdrop_color),
            restore_to_floating: false,
            floating_window_size: None,
            floating_pos: None,
            floating_preset_width_idx: None,
            floating_preset_height_idx: None,
            open_animation: None,
            open_origin: None,
            open_icon_size: 48.0,
            resize_animation: None,
            move_x_animation: None,
            move_y_animation: None,
            alpha_animation: None,
            focus_initialized: false,
            focus_active: false,
            focus_progress: 0.,
            focus_animation: None,
            touch_gesture_preview: None,
            touch_gesture_progress: 0.,
            touch_gesture_alpha: 1.,
            touch_gesture_scale: 1.,
            touch_gesture_offset: Point::from((0., 0.)),
            touch_gesture_pivot_frac: Point::from((0.5, 0.5)),
            touch_gesture_drag_delta: Point::from((0., 0.)),
            touch_gesture_anim: None,
            touch_gesture_offscreen: OffscreenBuffer::default(),
            touch_gesture_commit_deadline: None,
            interactive_move_offset: Point::from((0., 0.)),
            temporary_lift_y: 0.,
            unmap_snapshot: None,
            minimize_animation_hidden: false,
            placeholder_hidden_until: Cell::new(None),
            rounded_corner_damage: Default::default(),
            ssd,
            resize_handle_press: Cell::new(None),
            resize_handles_visible: Cell::new(false),
            view_size,
            scale,
            clock,
            options,
        }
    }

    pub fn update_config(
        &mut self,
        view_size: Size<f64, Logical>,
        scale: f64,
        options: Rc<Options>,
    ) {
        // If preset widths or heights changed, clear our stored preset index.
        if self.options.layout.preset_column_widths != options.layout.preset_column_widths {
            self.floating_preset_width_idx = None;
        }
        if self.options.layout.preset_window_heights != options.layout.preset_window_heights {
            self.floating_preset_height_idx = None;
        }

        self.view_size = view_size;
        self.scale = scale;
        self.options = options;

        self.fullscreen_backdrop
            .set_color(self.options.layout.fullscreen_backdrop_color);

        let ssd_rule = self.window.rules().ssd_titlebar == Some(true);
        if ssd_rule {
            let style = Rc::new(self.options.layout.ssd_titlebar.clone());
            match &mut self.ssd {
                Some(ssd) => ssd.update_style(style),
                None => {
                    self.ssd = Some(SsdTitlebarState::new(
                        self.clock.clone(),
                        style,
                        String::new(),
                        self.window.focused(),
                        self.window.is_urgent(),
                        self.sizing_mode.is_maximized_state(),
                    ));
                }
            }
        } else {
            self.ssd = None;
        }

        let round_max1 = |logical| round_logical_in_physical_max1(self.scale, logical);

        let rules = self.window.rules();

        let mut border_config = self.options.layout.border.merged_with(&rules.border);
        border_config.width = round_max1(border_config.width);
        self.border.update_config(border_config.into());

        let mut focus_ring_config = self
            .options
            .layout
            .focus_ring
            .merged_with(&rules.focus_ring);
        focus_ring_config.width = round_max1(focus_ring_config.width);
        self.focus_ring.update_config(focus_ring_config);

        let shadow_config = self.options.layout.shadow.merged_with(&rules.shadow);
        self.shadow.update_config(shadow_config);

        self.window.update_config(self.options.blur);
    }

    pub fn update_shaders(&mut self) {
        self.border.update_shaders();
        self.focus_ring.update_shaders();
        self.shadow.update_shaders();
    }

    pub fn update_window(&mut self) {
        let prev_sizing_mode = self.sizing_mode;
        self.sizing_mode = self.window.sizing_mode();

        if let Some(animate_from) = self.window.take_animation_snapshot() {
            let params = if let Some(resize) = self.resize_animation.take() {
                // Compute like in animated_window_size(), but using the snapshot geometry (since
                // the current one is already overwritten).
                let mut size = animate_from.size;

                let val = resize.anim.value();
                let size_from = resize.size_from;
                let tile_size_from = resize.tile_size_from;

                size.w = size_from.w + (size.w - size_from.w) * val;
                size.h = size_from.h + (size.h - size_from.h) * val;

                let mut tile_size = animate_from.size;
                if prev_sizing_mode.is_fullscreen() {
                    tile_size.w = f64::max(tile_size.w, self.view_size.w);
                    tile_size.h = f64::max(tile_size.h, self.view_size.h);
                } else if prev_sizing_mode.is_normal_or_column_maximized() && !self.border.is_off()
                {
                    let width = self.border.width();
                    tile_size.w += width * 2.;
                    tile_size.h += width * 2.;
                }

                tile_size.w = tile_size_from.w + (tile_size.w - tile_size_from.w) * val;
                tile_size.h = tile_size_from.h + (tile_size.h - tile_size_from.h) * val;

                let fullscreen_from = resize
                    .fullscreen_progress
                    .map(|anim| anim.clamped_value().clamp(0., 1.))
                    .unwrap_or(if prev_sizing_mode.is_fullscreen() {
                        1.
                    } else {
                        0.
                    });

                let expanded_from = resize
                    .expanded_progress
                    .map(|anim| anim.clamped_value().clamp(0., 1.))
                    .unwrap_or(if prev_sizing_mode.is_normal_or_column_maximized() {
                        0.
                    } else {
                        1.
                    });

                // Also try to reuse the existing offscreen buffer if we have one.
                (
                    size,
                    tile_size,
                    fullscreen_from,
                    expanded_from,
                    resize.offscreen,
                )
            } else {
                let size = animate_from.size;

                // Compute like in tile_size().
                let mut tile_size = size;
                if prev_sizing_mode.is_fullscreen() {
                    tile_size.w = f64::max(tile_size.w, self.view_size.w);
                    tile_size.h = f64::max(tile_size.h, self.view_size.h);
                } else if prev_sizing_mode.is_normal_or_column_maximized() && !self.border.is_off()
                {
                    let width = self.border.width();
                    tile_size.w += width * 2.;
                    tile_size.h += width * 2.;
                }

                let fullscreen_from = if prev_sizing_mode.is_fullscreen() {
                    1.
                } else {
                    0.
                };

                let expanded_from = if prev_sizing_mode.is_normal_or_column_maximized() {
                    0.
                } else {
                    1.
                };

                (
                    size,
                    tile_size,
                    fullscreen_from,
                    expanded_from,
                    OffscreenBuffer::default(),
                )
            };
            let (size_from, tile_size_from, fullscreen_from, expanded_from, offscreen) = params;

            let change = self.window.size().to_f64().to_point() - size_from.to_point();
            let change = f64::max(change.x.abs(), change.y.abs());
            let tile_change = self.tile_size().to_f64().to_point() - tile_size_from.to_point();
            let tile_change = f64::max(tile_change.x.abs(), tile_change.y.abs());
            let change = f64::max(change, tile_change);
            if change > RESIZE_ANIMATION_THRESHOLD {
                let anim = Animation::new(
                    self.clock.clone(),
                    0.,
                    1.,
                    0.,
                    self.options.animations.window_resize.anim,
                );

                let fullscreen_to = if self.sizing_mode.is_fullscreen() {
                    1.
                } else {
                    0.
                };
                let expanded_to = if self.sizing_mode.is_normal_or_column_maximized() {
                    0.
                } else {
                    1.
                };
                let fullscreen_progress = (fullscreen_from != fullscreen_to)
                    .then(|| anim.restarted(fullscreen_from, fullscreen_to, 0.));
                let expanded_progress = (expanded_from != expanded_to)
                    .then(|| anim.restarted(expanded_from, expanded_to, 0.));

                self.resize_animation = Some(ResizeAnimation {
                    anim,
                    size_from,
                    snapshot: animate_from,
                    offscreen,
                    tile_size_from,
                    fullscreen_progress,
                    expanded_progress,
                });
            } else {
                self.resize_animation = None;
            }
        }

        let round_max1 = |logical| round_logical_in_physical_max1(self.scale, logical);

        let rules = self.window.rules();
        let mut border_config = self.options.layout.border.merged_with(&rules.border);
        border_config.width = round_max1(border_config.width);
        self.border.update_config(border_config.into());

        let mut focus_ring_config = self
            .options
            .layout
            .focus_ring
            .merged_with(&rules.focus_ring);
        focus_ring_config.width = round_max1(focus_ring_config.width);
        self.focus_ring.update_config(focus_ring_config);

        let shadow_config = self.options.layout.shadow.merged_with(&rules.shadow);
        self.shadow.update_config(shadow_config);

        let window_size = self.window_size();
        let radius = self
            .window
            .geometry_corner_radius()
            .fit_to(window_size.w as f32, window_size.h as f32);
        self.rounded_corner_damage.set_corner_radius(radius);
    }

    pub fn advance_animations(&mut self) {
        if self
            .placeholder_hidden_until
            .get()
            .is_some_and(|until| Instant::now() >= until)
        {
            self.placeholder_hidden_until.set(None);
        }

        if let Some(open) = &mut self.open_animation {
            if open.is_done() {
                self.open_animation = None;
            }
        }

        if let Some(resize) = &mut self.resize_animation {
            if resize.anim.is_done() {
                self.resize_animation = None;
            }
        }

        if let Some(move_) = &mut self.move_x_animation {
            if move_.anim.is_done() {
                self.move_x_animation = None;
            }
        }
        if let Some(move_) = &mut self.move_y_animation {
            if move_.anim.is_done() {
                self.move_y_animation = None;
            }
        }

        if let Some(alpha) = &mut self.alpha_animation {
            if !alpha.hold_after_done && alpha.anim.is_done() {
                self.alpha_animation = None;
            }
        }

        if self.touch_gesture_anim.is_some() {
            let (progress, done) = {
                let anim = self.touch_gesture_anim.as_mut().unwrap();
                (anim.clamped_value().clamp(0., 1.), anim.is_done())
            };
            self.touch_gesture_progress = progress;
            if done {
                self.touch_gesture_anim = None;
                self.touch_gesture_preview = None;
                self.touch_gesture_progress = 0.;
                self.touch_gesture_alpha = 1.;
                self.touch_gesture_scale = 1.;
                self.touch_gesture_offset = Point::from((0., 0.));
                self.touch_gesture_pivot_frac = Point::from((0.5, 0.5));
                self.touch_gesture_drag_delta = Point::from((0., 0.));
                self.touch_gesture_commit_deadline = None;
            } else {
                self.apply_touch_gesture_visual();
            }
        } else if let Some(deadline) = self.touch_gesture_commit_deadline {
            if Instant::now() >= deadline {
                self.touch_gesture_commit_deadline = None;
                self.cancel_touch_gesture_preview();
            }
        }

        let Self {
            window,
            ssd,
            sizing_mode,
            ..
        } = self;
        if let Some(ssd) = ssd {
            ssd.set_focused(window.focused());
            ssd.set_urgent(window.is_urgent());
            ssd.set_maximized(sizing_mode.is_maximized_state());
            window.with_title(&mut |title| ssd.set_title(title));
        }
    }

    pub fn are_animations_ongoing(&self) -> bool {
        self.are_transitions_ongoing()
            || self.window.rules().baba_is_float == Some(true)
            || self.window.are_popup_animations_ongoing()
    }

    pub fn are_transitions_ongoing(&self) -> bool {
        self.is_placeholder_hidden()
            || self.open_animation.is_some()
            || self.resize_animation.is_some()
            || self.move_x_animation.is_some()
            || self.move_y_animation.is_some()
            || self
                .alpha_animation
                .as_ref()
                .is_some_and(|alpha| !alpha.anim.is_done())
            || self
                .focus_animation
                .as_ref()
                .is_some_and(|anim| !anim.is_done())
            || self
                .ssd
                .as_ref()
                .is_some_and(|ssd| ssd.are_animations_ongoing())
            || self.touch_gesture_anim.is_some()
    }

    pub fn is_moving_between_workspaces(&self) -> bool {
        self.move_y_animation
            .as_ref()
            .is_some_and(|anim| anim.is_between_workspaces)
            || self
                .move_x_animation
                .as_ref()
                .is_some_and(|anim| anim.is_between_workspaces)
    }

    fn focus_progress_for(&mut self, is_active: bool) -> f64 {
        if !self.focus_initialized {
            self.focus_initialized = true;
            self.focus_active = is_active;
            self.focus_progress = if is_active { 1. } else { 0. };
            return self.focus_progress;
        }

        if self.focus_active != is_active {
            self.focus_active = is_active;
            let to = if is_active { 1. } else { 0. };
            let config = niri_config::Animation {
                off: self.options.animations.off,
                kind: niri_config::animations::Kind::Easing(
                    niri_config::animations::EasingParams {
                        duration_ms: FOCUS_ANIMATION_MS,
                        curve: niri_config::animations::Curve::EaseOutCubic,
                    },
                ),
            };
            self.focus_animation = Some(Animation::new(
                self.clock.clone(),
                self.focus_progress,
                to,
                0.,
                config,
            ));
        }

        if let Some(anim) = &self.focus_animation {
            self.focus_progress = anim.value().clamp(0., 1.);
            if anim.is_done() {
                self.focus_animation = None;
                self.focus_progress = if self.focus_active { 1. } else { 0. };
            }
        }
        self.focus_progress
    }

    pub fn update_render_elements(&mut self, is_active: bool, view_rect: Rectangle<f64, Logical>) {
        let focus_progress = self.focus_progress_for(is_active) as f32;
        let rules = self.window.rules();
        let animated_tile_size = self.animated_tile_size();
        let expanded_progress = self.expanded_progress();

        let draw_border_with_background = rules
            .draw_border_with_background
            .unwrap_or_else(|| !self.window.has_ssd());
        let border_width = self.visual_border_width().unwrap_or(0.);

        // Do the inverse of tile_size() in order to handle the unfullscreen animation for windows
        // that were smaller than the fullscreen size, and therefore their animated_window_size() is
        // currently much smaller than the tile size.
        let mut border_window_size = animated_tile_size;
        border_window_size.w -= border_width * 2.;
        border_window_size.h -= border_width * 2.;

        // FIXME: this takes into account the animation from normal sizing mode to
        // maximized/fullscreen, but it doesn't take into account the corner radius animation from
        // the window itself.
        //
        // Currently, an easy way to see the problem is to start from a window with a nonzero
        // radius, then go from windowed fullscreen (that forces 0 radius) to regular fullscreen.
        // At the start of the animation, windowed fullscreen becomes false, but the window hasn't
        // animated to the normal fullscreen yet, so the radius here jumps to its nonzero value,
        // even though it should remain zero throughout.
        //
        // Later, when windows get the surface shape protocol with radii, this issue will happen
        // when that changes between animated commits.
        let radius = self
            .window
            .geometry_corner_radius()
            .expanded_by(border_width as f32)
            .scaled_by(1. - expanded_progress as f32);
        self.border.update_render_elements_with_progress(
            border_window_size,
            focus_progress,
            !draw_border_with_background,
            self.window.is_urgent(),
            Rectangle::new(
                view_rect.loc - Point::from((border_width, border_width)),
                view_rect.size,
            ),
            radius,
            self.scale,
            1. - expanded_progress as f32,
        );

        let radius = if self.visual_border_width().is_some() {
            radius
        } else {
            self.window
                .geometry_corner_radius()
                .scaled_by(1. - expanded_progress as f32)
        };
        self.shadow.update_render_elements(
            animated_tile_size,
            is_active,
            radius,
            self.scale,
            1. - expanded_progress as f32,
        );

        let draw_focus_ring_with_background = if self.border.is_off() {
            draw_border_with_background
        } else {
            false
        };
        let radius = radius.expanded_by(self.focus_ring.width() as f32);
        self.focus_ring.update_render_elements_with_progress(
            animated_tile_size,
            focus_progress,
            !draw_focus_ring_with_background,
            self.window.is_urgent(),
            view_rect,
            radius,
            self.scale,
            1. - expanded_progress as f32,
        );

        self.fullscreen_backdrop.resize(animated_tile_size);
    }

    pub fn scale(&self) -> f64 {
        self.scale
    }

    fn animation_offset(&self) -> Point<f64, Logical> {
        let mut offset = Point::from((0., 0.));

        if let Some(move_) = &self.move_x_animation {
            offset.x += move_.from * move_.anim.value();
        }
        if let Some(move_) = &self.move_y_animation {
            offset.y += move_.from * move_.anim.value();
        }

        offset += self.interactive_move_offset;

        offset
    }

    pub fn render_offset(&self) -> Point<f64, Logical> {
        let mut offset = self.animation_offset();
        offset.y -= self.temporary_lift_y;
        offset
    }

    pub fn temporary_lift_y(&self) -> f64 {
        self.temporary_lift_y
    }

    pub fn set_temporary_lift_y(&mut self, lift_y: f64) {
        self.temporary_lift_y = if lift_y.is_finite() && lift_y > 0. {
            lift_y
        } else {
            0.
        };
    }

    pub fn set_open_icon_size(&mut self, icon_size: f64) {
        if icon_size.is_finite() && icon_size > 0. {
            self.open_icon_size = icon_size;
        }
    }

    pub fn open_icon_size(&self) -> f64 {
        self.open_icon_size
    }

    pub fn start_open_animation(&mut self, origin: Option<Point<f64, Logical>>) {
        self.open_origin = origin;
        self.open_animation = Some(OpenAnimation::new_with_icon_size(
            Animation::new(
                self.clock.clone(),
                0.,
                1.,
                0.,
                self.options.animations.window_open.anim,
            ),
            origin,
            self.open_icon_size,
        ));
    }

    pub fn open_origin(&self) -> Option<Point<f64, Logical>> {
        self.open_origin
    }

    /// Placeholder-managed launch: keep the origin for close symmetry, but let the shell's
    /// launch card own the entire visual transition.
    ///
    /// The window is rendered as zero elements until [`Self::finish_placeholder_launch`] (the
    /// shell's card has reached the window rect) or the safety timeout expires. This prevents
    /// the real full-size window from appearing behind the still-small launch card.
    pub fn start_placeholder_launch(&mut self, origin: Option<Point<f64, Logical>>) {
        self.start_placeholder_launch_with_timeout(origin, PLACEHOLDER_LAUNCH_TIMEOUT);
    }

    /// [`Self::start_placeholder_launch`] with an explicit safety timeout (tests use a short
    /// one).
    pub fn start_placeholder_launch_with_timeout(
        &mut self,
        origin: Option<Point<f64, Logical>>,
        timeout: Duration,
    ) {
        self.open_origin = origin;
        self.placeholder_hidden_until
            .set(Some(Instant::now() + timeout));
    }

    /// Whether the tile currently contributes no render elements because a shell launch card
    /// is covering its final rect.
    pub fn is_placeholder_hidden(&self) -> bool {
        self.placeholder_hidden_until
            .get()
            .is_some_and(|until| Instant::now() < until)
    }

    /// Reveals the window after the shell's launch card reached its final rect.
    ///
    /// Returns whether the window was still hidden (or had a pending placeholder state). The
    /// reveal is a short alpha fade using the configured window-open timing; if the safety
    /// timeout already elapsed, the window is (or is about to be) visible and no fade is
    /// restarted.
    pub fn finish_placeholder_launch(&mut self) -> bool {
        let Some(until) = self.placeholder_hidden_until.take() else {
            return false;
        };

        if Instant::now() < until {
            let mut config = self.options.animations.window_open.anim;
            config.off = self.options.animations.off || config.off;
            self.animate_alpha(0., 1., config);
        }
        true
    }

    pub fn resize_animation(&self) -> Option<&Animation> {
        self.resize_animation.as_ref().map(|resize| &resize.anim)
    }

    pub fn animate_move_from(&mut self, from: Point<f64, Logical>) {
        self.animate_move_from_with_config(from, self.options.animations.window_movement.0);
    }

    pub fn animate_move_from_with_config(
        &mut self,
        from: Point<f64, Logical>,
        config: niri_config::Animation,
    ) {
        self.animate_move_x_from_with_config(from.x, config);
        self.animate_move_y_from_with_config(from.y, config);
    }

    pub fn animate_move_x_from(&mut self, from: f64) {
        self.animate_move_x_from_with_config(from, self.options.animations.window_movement.0);
    }

    pub fn animate_move_x_from_with_config(&mut self, from: f64, config: niri_config::Animation) {
        let current_offset = self.render_offset().x;

        // Preserve the previous config if ongoing.
        let move_ = self.move_x_animation.take();
        let current_between = move_
            .as_ref()
            .is_some_and(|move_| move_.is_between_workspaces);
        let anim = move_.map(|move_| move_.anim);
        let anim = anim
            .map(|anim| anim.restarted(1., 0., 0.))
            .unwrap_or_else(|| Animation::new(self.clock.clone(), 1., 0., 0., config));

        self.move_x_animation = Some(MoveAnimation {
            anim,
            from: from + current_offset,
            is_between_workspaces: current_between,
        });
    }

    pub fn animate_move_y_from(&mut self, from: f64) {
        self.animate_move_y_from_with_config(from, self.options.animations.window_movement.0);
    }

    pub fn animate_move_y_from_with_config(&mut self, from: f64, config: niri_config::Animation) {
        let current_offset = self.animation_offset().y;

        // Preserve the previous config if ongoing.
        let move_ = self.move_y_animation.take();
        let current_between = move_
            .as_ref()
            .is_some_and(|move_| move_.is_between_workspaces);
        let anim = move_.map(|move_| move_.anim);
        let anim = anim
            .map(|anim| anim.restarted(1., 0., 0.))
            .unwrap_or_else(|| Animation::new(self.clock.clone(), 1., 0., 0., config));

        self.move_y_animation = Some(MoveAnimation {
            anim,
            from: from + current_offset,
            is_between_workspaces: current_between,
        });
    }

    pub fn offset_move_y_anim_current(&mut self, offset: f64) {
        if let Some(move_) = self.move_y_animation.as_mut() {
            // If the anim is almost done, there's little point trying to offset it; we can let
            // things jump. If it turns out like a bad idea, we could restart the anim instead.
            let value = move_.anim.value();
            if value > 0.001 {
                move_.from += offset / value;
            }
        }
    }

    pub fn stop_move_animations(&mut self) {
        self.move_x_animation = None;
        self.move_y_animation = None;
    }

    pub fn set_anim_y_between_workspaces(&mut self) {
        if let Some(anim) = &mut self.move_y_animation {
            anim.is_between_workspaces = true;
        }
    }

    pub fn animate_alpha(&mut self, from: f64, to: f64, config: niri_config::Animation) {
        let from = from.clamp(0., 1.);
        let to = to.clamp(0., 1.);

        let (current, offscreen) = if let Some(alpha) = self.alpha_animation.take() {
            (alpha.anim.clamped_value(), alpha.offscreen)
        } else {
            (from, OffscreenBuffer::default())
        };

        self.alpha_animation = Some(AlphaAnimation {
            anim: Animation::new(self.clock.clone(), current, to, 0., config),
            hold_after_done: false,
            offscreen,
        });
    }

    pub fn ensure_alpha_animates_to_1(&mut self) {
        if let Some(alpha) = &self.alpha_animation {
            if alpha.anim.to() != 1. {
                // Cancel animation instead of starting a new one because the user likely wants to
                // see the tile right away.
                self.alpha_animation = None;
            }
        }
    }

    pub fn hold_alpha_animation_after_done(&mut self) {
        if let Some(alpha) = &mut self.alpha_animation {
            alpha.hold_after_done = true;
        }
    }

    pub fn window(&self) -> &W {
        &self.window
    }

    pub fn window_mut(&mut self) -> &mut W {
        &mut self.window
    }

    pub fn sizing_mode(&self) -> SizingMode {
        self.sizing_mode
    }

    fn fullscreen_progress(&self) -> f64 {
        if let Some(resize) = &self.resize_animation {
            if let Some(anim) = &resize.fullscreen_progress {
                return anim.clamped_value().clamp(0., 1.);
            }
        }

        if self.sizing_mode.is_fullscreen() {
            1.
        } else {
            0.
        }
    }

    fn expanded_progress(&self) -> f64 {
        if let Some(resize) = &self.resize_animation {
            if let Some(anim) = &resize.expanded_progress {
                return anim.clamped_value().clamp(0., 1.);
            }
        }

        if self.sizing_mode.is_normal_or_column_maximized() {
            0.
        } else {
            1.
        }
    }

    /// Returns `None` if the border is hidden and `Some(width)` if it should be shown.
    pub fn effective_border_width(&self) -> Option<f64> {
        if !self.sizing_mode.is_normal_or_column_maximized() {
            return None;
        }

        if self.border.is_off() {
            return None;
        }

        Some(self.border.width())
    }

    fn visual_border_width(&self) -> Option<f64> {
        if self.border.is_off() {
            return None;
        }

        let expanded_progress = self.expanded_progress();

        // Only hide the border when fully expanded to avoid jarring border appearance.
        if expanded_progress == 1. {
            return None;
        }

        // FIXME: would be cool to, like, gradually resize the border from full width to 0 during
        // fullscreening, but the rest of the code isn't quite ready for that yet. It needs to
        // handle things like computing intermediate tile size when an animated resize starts during
        // an animated unfullscreen resize.
        Some(self.border.width())
    }

    /// Height the compositor-drawn titlebar takes from the top of the tile.
    ///
    /// Zero when the rule is off or while the window is fullscreen, which hands the whole
    /// height back to the client.
    pub fn ssd_bar_height(&self) -> f64 {
        if self.sizing_mode.is_fullscreen() {
            return 0.;
        }
        self.ssd.as_ref().map_or(0., |ssd| ssd.bar_height())
    }

    /// The titlebar's rectangle within this tile.
    pub fn ssd_bar_rect(&self) -> Option<Rectangle<f64, Logical>> {
        let ssd = self.ssd.as_ref()?;
        let height = self.ssd_bar_height();
        if height <= 0. {
            return None;
        }
        let border = self.effective_border_width().unwrap_or(0.);
        Some(ssd_titlebar::bar_rect_inset(
            Size::from((self.tile_size().w, height)),
            ssd.style(),
            border,
        ))
    }

    pub fn ssd_style(&self) -> Option<&niri_config::SsdTitlebar> {
        self.ssd.as_ref().map(|ssd| ssd.style())
    }

    pub fn set_ssd_hover(&self, hover: Option<SsdButton>) -> bool {
        let Some(ssd) = &self.ssd else {
            return false;
        };
        if ssd.hovered() == hover {
            return false;
        }
        ssd.set_hover(hover);
        true
    }

    pub fn set_ssd_pressed(&self, pressed: Option<SsdButton>) -> bool {
        let Some(ssd) = &self.ssd else {
            return false;
        };
        if ssd.pressed() == pressed {
            return false;
        }
        ssd.set_pressed(pressed);
        true
    }

    pub fn ssd_hit(&self, point: Point<f64, Logical>) -> Option<SsdHit> {
        let ssd = self.ssd.as_ref()?;
        if self.ssd_bar_height() <= 0. {
            return None;
        }
        let bar = self.ssd_bar_rect()?;
        ssd_titlebar::hit(bar.size, ssd.style(), point - bar.loc)
    }

    /// Distance from the tile's top edge to the window content: the border plus any
    /// compositor-drawn titlebar. Top corner grips start below it.
    fn resize_handle_top_inset(&self) -> f64 {
        self.effective_border_width().unwrap_or(0.) + self.ssd_bar_height()
    }

    /// The touch corner grip under a tile-local point, if this tile can be resized.
    pub fn resize_handle_hit(&self, point: Point<f64, Logical>) -> Option<ResizeHandle> {
        if !self.sizing_mode.is_normal() {
            return None;
        }
        ResizeHandle::hit(
            self.tile_size().to_f64(),
            self.resize_handle_top_inset(),
            point,
        )
    }

    /// Highlights or clears one corner grip. Returns whether the render state changed.
    pub fn set_resize_handle_press(&self, pressed: Option<ResizeHandle>) -> bool {
        if self.resize_handle_press.get() == pressed {
            return false;
        }
        self.resize_handle_press.set(pressed);
        true
    }

    /// Whether to draw the corner grips this frame.
    pub fn set_resize_handles_visible(&self, visible: bool) {
        self.resize_handles_visible.set(visible);
    }

    /// Returns the location of the window's visual geometry within this Tile.
    pub fn window_loc(&self) -> Point<f64, Logical> {
        let mut loc = Point::from((0., 0.));

        let window_size = self.animated_window_size();
        let target_size = self.animated_tile_size();

        // Center the window within its tile.
        //
        // - Without borders, the sizes match, so this difference is zero.
        // - Borders always match from all sides, so this difference is pre-rounded to physical.
        // - In fullscreen, if the window is smaller than the tile, then it gets centered, otherwise
        //   the tile size matches the window.
        // - During animations, the window remains centered within the tile; this is important for
        //   the to/from fullscreen animation.
        loc.x += (target_size.w - window_size.w) / 2.;
        let bar = self.ssd_bar_height();
        if bar > 0. {
            // The titlebar takes the top of the tile; the border still wraps the client.
            let border = self.effective_border_width().unwrap_or(0.);
            loc.y += border + bar;
        } else {
            loc.y += (target_size.h - window_size.h) / 2.;
        }

        // Round to physical pixels.
        loc = loc
            .to_physical_precise_round(self.scale)
            .to_logical(self.scale);

        loc
    }

    pub fn tile_size(&self) -> Size<f64, Logical> {
        let mut size = self.window_size();

        if self.sizing_mode.is_fullscreen() {
            // Normally we'd just return the fullscreen size here, but this makes things a bit
            // nicer if a fullscreen window is bigger than the fullscreen size for some reason.
            size.w = f64::max(size.w, self.view_size.w);
            size.h = f64::max(size.h, self.view_size.h);
            return size;
        }

        if let Some(width) = self.effective_border_width() {
            size.w += width * 2.;
            size.h += width * 2.;
        }

        size.h += self.ssd_bar_height();
        size
    }

    pub fn tile_expected_or_current_size(&self) -> Size<f64, Logical> {
        let mut size = self.window_expected_or_current_size();

        if self.sizing_mode.is_fullscreen() {
            // Normally we'd just return the fullscreen size here, but this makes things a bit
            // nicer if a fullscreen window is bigger than the fullscreen size for some reason.
            size.w = f64::max(size.w, self.view_size.w);
            size.h = f64::max(size.h, self.view_size.h);
            return size;
        }

        if let Some(width) = self.effective_border_width() {
            size.w += width * 2.;
            size.h += width * 2.;
        }

        size.h += self.ssd_bar_height();
        size
    }

    pub fn window_size(&self) -> Size<f64, Logical> {
        let mut size = self.window.size().to_f64();
        size = size
            .to_physical_precise_round(self.scale)
            .to_logical(self.scale);
        size
    }

    pub fn window_expected_or_current_size(&self) -> Size<f64, Logical> {
        let size = self.window.expected_size();
        let mut size = size.unwrap_or_else(|| self.window.size()).to_f64();
        size = size
            .to_physical_precise_round(self.scale)
            .to_logical(self.scale);
        size
    }

    pub fn animated_window_size(&self) -> Size<f64, Logical> {
        let mut size = self.window_size();

        if let Some(resize) = &self.resize_animation {
            let val = resize.anim.value();
            let size_from = resize.size_from.to_f64();

            size.w = f64::max(1., size_from.w + (size.w - size_from.w) * val);
            size.h = f64::max(1., size_from.h + (size.h - size_from.h) * val);
            size = size
                .to_physical_precise_round(self.scale)
                .to_logical(self.scale);
        }

        size
    }

    pub fn animated_tile_size(&self) -> Size<f64, Logical> {
        let mut size = self.tile_size();

        if let Some(resize) = &self.resize_animation {
            let val = resize.anim.value();
            let size_from = resize.tile_size_from.to_f64();

            size.w = f64::max(1., size_from.w + (size.w - size_from.w) * val);
            size.h = f64::max(1., size_from.h + (size.h - size_from.h) * val);
            size = size
                .to_physical_precise_round(self.scale)
                .to_logical(self.scale);
        }

        size
    }

    pub fn buf_loc(&self) -> Point<f64, Logical> {
        let mut loc = Point::from((0., 0.));
        loc += self.window_loc();
        loc += self.window.buf_loc().to_f64();
        loc
    }

    /// Returns a partially-filled [`WindowLayout`].
    ///
    /// Only the sizing properties that a [`Tile`] can fill are filled.
    pub fn ipc_layout_template(&self) -> WindowLayout {
        WindowLayout {
            pos_in_scrolling_layout: None,
            tile_size: self.tile_size().into(),
            window_size: self.window().size().into(),
            tile_pos_in_workspace_view: None,
            window_offset_in_tile: self.window_loc().into(),
            lift_y: self.temporary_lift_y,
        }
    }

    fn is_in_input_region(&self, mut point: Point<f64, Logical>) -> bool {
        point -= self.window_loc().to_f64();
        self.window.is_in_input_region(point)
    }

    fn is_in_activation_region(&self, point: Point<f64, Logical>) -> bool {
        let activation_region = Rectangle::from_size(self.tile_size());
        activation_region.contains(point)
    }

    pub fn hit(&self, point: Point<f64, Logical>) -> Option<HitType> {
        let offset = self.bob_offset();
        let point = point - offset;

        if let Some(hit) = self.ssd_hit(point) {
            return Some(HitType::Ssd { hit });
        }

        if self.is_in_input_region(point) {
            let win_pos = self.buf_loc() + offset;
            Some(HitType::Input { win_pos })
        } else if self.is_in_activation_region(point) {
            Some(HitType::Activate {
                is_tab_indicator: false,
            })
        } else {
            None
        }
    }

    pub fn request_tile_size(
        &mut self,
        size: Size<f64, Logical>,
        animate: bool,
        transaction: Option<Transaction>,
    ) {
        self.request_tile_size_with_mode(size, SizingMode::Normal, animate, transaction);
    }

    pub fn request_tile_size_with_mode(
        &mut self,
        mut size: Size<f64, Logical>,
        mode: SizingMode,
        animate: bool,
        transaction: Option<Transaction>,
    ) {
        // Can't go through effective_border_width() because we might be fullscreen.
        if !self.border.is_off() {
            let width = self.border.width();
            size.w = f64::max(1., size.w - width * 2.);
            size.h = f64::max(1., size.h - width * 2.);
        }
        size.h = f64::max(1., size.h - self.ssd_bar_height());

        // The size request has to be i32 unfortunately, due to Wayland. We floor here instead of
        // round to avoid situations where proportionally-sized columns don't fit on the screen
        // exactly.
        self.window
            .request_size(size.to_i32_floor(), mode, animate, transaction);
    }

    pub fn tile_width_for_window_width(&self, size: f64) -> f64 {
        if self.border.is_off() {
            size
        } else {
            size + self.border.width() * 2.
        }
    }

    pub fn tile_height_for_window_height(&self, size: f64) -> f64 {
        let size = if self.border.is_off() {
            size
        } else {
            size + self.border.width() * 2.
        };
        size + self.ssd_bar_height()
    }

    pub fn window_width_for_tile_width(&self, size: f64) -> f64 {
        if self.border.is_off() {
            size
        } else {
            size - self.border.width() * 2.
        }
    }

    pub fn window_height_for_tile_height(&self, size: f64) -> f64 {
        let size = size - self.ssd_bar_height();
        if self.border.is_off() {
            size
        } else {
            size - self.border.width() * 2.
        }
    }

    pub fn request_maximized(
        &mut self,
        size: Size<f64, Logical>,
        animate: bool,
        transaction: Option<Transaction>,
    ) {
        let mut size = size;
        // The titlebar sits at the top of the tile, so the maximized client is that much
        // shorter.
        size.h = f64::max(1., size.h - self.ssd_bar_height());
        let size = size.to_i32_round();
        let rules = self.window.rules();
        let size = rules.apply_max_size(size);
        let size = rules.apply_min_size(size);

        self.window
            .request_size(size, SizingMode::Maximized, animate, transaction);
    }

    pub fn request_fullscreen(&mut self, animate: bool, transaction: Option<Transaction>) {
        // Round up: on fractional scaling the logical output size can be fractional, and
        // rounding down leaves the client one or more physical pixels short of the screen.
        // The overflow is clipped, so the fullscreen window always covers every output pixel.
        let size = self.view_size.to_i32_ceil();
        let rules = self.window.rules();
        let size = rules.apply_max_size(size);
        let size = rules.apply_min_size(size);

        self.window
            .request_size(size, SizingMode::Fullscreen, animate, transaction);
    }

    /// Set the visual progress of a touchscreen close/fullscreen preview.
    pub(super) fn set_touch_gesture_preview(
        &mut self,
        kind: TouchGesturePreviewKind,
        progress: f64,
    ) {
        let progress = progress.clamp(0., 1.);
        self.touch_gesture_preview = Some(kind);
        self.touch_gesture_progress = progress;
        self.touch_gesture_anim = None;
        self.touch_gesture_commit_deadline = None;
        self.apply_touch_gesture_visual();
    }

    /// Set the normalized finger pivot and live centroid drag delta for pinch-to-close.
    pub(super) fn set_touch_gesture_pinch_anchor(
        &mut self,
        pivot_frac: Point<f64, Logical>,
        drag_delta: Point<f64, Logical>,
    ) {
        self.touch_gesture_pivot_frac = Point::from((
            pivot_frac.x.clamp(0.15, 0.85),
            pivot_frac.y.clamp(0.15, 0.85),
        ));
        self.touch_gesture_drag_delta = Point::from((
            drag_delta.x.clamp(-280., 280.),
            drag_delta.y.clamp(-280., 280.),
        ));
        self.apply_touch_gesture_visual();
    }

    fn apply_touch_gesture_visual(&mut self) {
        let Some(kind) = self.touch_gesture_preview else {
            self.touch_gesture_alpha = 1.;
            self.touch_gesture_scale = 1.;
            self.touch_gesture_offset = Point::from((0., 0.));
            return;
        };
        let p = self.touch_gesture_progress.clamp(0., 1.);
        let (alpha, scale, offset) = match kind {
            TouchGesturePreviewKind::Close => (
                (1. - 0.85 * p).max(0.08),
                1. - 0.28 * p,
                Point::from((0., 48. * p)),
            ),
            TouchGesturePreviewKind::PinchClose => {
                // iPadOS-style glass card shrinking cleanly inside the user's fingers.
                let follow = 0.85 * p.sqrt();
                (
                    (1. - 0.16 * p * p).clamp(0.84, 1.),
                    (1. - 0.74 * p).max(0.24),
                    Point::from((
                        self.touch_gesture_drag_delta.x * follow,
                        self.touch_gesture_drag_delta.y * follow,
                    )),
                )
            }
            TouchGesturePreviewKind::ExitFullscreen => (
                (1. - 0.30 * p).max(0.65),
                1. - 0.16 * p,
                Point::from((0., 40. * p)),
            ),
            TouchGesturePreviewKind::EnterFullscreen => {
                (1., 1. + 0.06 * p, Point::from((0., -18. * p)))
            }
        };
        self.touch_gesture_alpha = alpha;
        self.touch_gesture_scale = scale;
        self.touch_gesture_offset = offset;
    }

    pub(super) fn clear_touch_gesture_preview(&mut self) {
        self.touch_gesture_preview = None;
        self.touch_gesture_progress = 0.;
        self.touch_gesture_pivot_frac = Point::from((0.5, 0.5));
        self.touch_gesture_drag_delta = Point::from((0., 0.));
        self.touch_gesture_anim = None;
        self.touch_gesture_commit_deadline = None;
        self.apply_touch_gesture_visual();
    }

    /// Hold the committed close preview progress briefly until the client unmaps so
    /// there is no snap-back flash before `ClosingWindow` takes over. If the client
    /// refuses to close before the timeout expires, the preview animates back cleanly.
    pub(super) fn hold_touch_gesture_close_commit(&mut self) {
        if !self
            .touch_gesture_preview
            .is_some_and(TouchGesturePreviewKind::is_close)
        {
            return;
        }
        self.touch_gesture_anim = None;
        self.touch_gesture_commit_deadline = Some(Instant::now() + TOUCH_CLOSE_COMMIT_TIMEOUT);
    }

    /// Animate a cancelled preview back to rest.
    pub(super) fn cancel_touch_gesture_preview(&mut self) {
        if self.touch_gesture_preview.is_none() {
            return;
        }
        self.touch_gesture_commit_deadline = None;
        let config = self.options.animations.window_movement.0;
        let from = self.touch_gesture_progress;
        self.touch_gesture_anim = Some(Animation::new(self.clock.clone(), from, 0., 0., config));
    }

    pub(super) fn touch_gesture_preview(&self) -> Option<TouchGesturePreviewKind> {
        self.touch_gesture_preview
    }

    pub(super) fn touch_gesture_progress(&self) -> f64 {
        self.touch_gesture_progress
    }

    pub(super) fn touch_gesture_close_progress(&self) -> f64 {
        if self
            .touch_gesture_preview
            .is_some_and(TouchGesturePreviewKind::is_close)
        {
            self.touch_gesture_progress.clamp(0., 1.)
        } else {
            0.
        }
    }

    pub(super) fn touch_gesture_close_state(&self) -> TouchCloseState {
        if self
            .touch_gesture_preview
            .is_some_and(TouchGesturePreviewKind::is_close)
        {
            TouchCloseState {
                progress: self.touch_gesture_progress.clamp(0., 1.),
                pinch: self.touch_gesture_preview == Some(TouchGesturePreviewKind::PinchClose),
                pivot_frac: self.touch_gesture_pivot_frac,
                offset: self.touch_gesture_offset,
            }
        } else {
            TouchCloseState::default()
        }
    }

    #[cfg(test)]
    pub(super) fn touch_gesture_visual(&self) -> (f64, f64, f64) {
        (
            self.touch_gesture_alpha,
            self.touch_gesture_scale,
            self.touch_gesture_offset.y,
        )
    }

    pub fn min_size_nonfullscreen(&self) -> Size<f64, Logical> {
        let mut size = self.window.min_size().to_f64();

        // Can't go through effective_border_width() because we might be fullscreen.
        if !self.border.is_off() {
            let width = self.border.width();

            size.w = f64::max(1., size.w);
            size.h = f64::max(1., size.h);

            size.w += width * 2.;
            size.h += width * 2.;
        }

        size.h += self.ssd_bar_height();
        size
    }

    pub fn max_size_nonfullscreen(&self) -> Size<f64, Logical> {
        let mut size = self.window.max_size().to_f64();

        // Can't go through effective_border_width() because we might be fullscreen.
        if !self.border.is_off() {
            let width = self.border.width();

            if size.w > 0. {
                size.w += width * 2.;
            }
            if size.h > 0. {
                size.h += width * 2.;
            }
        }

        if size.h > 0. {
            size.h += self.ssd_bar_height();
        }
        size
    }

    pub fn bob_offset(&self) -> Point<f64, Logical> {
        if self.window.rules().baba_is_float != Some(true) {
            return Point::from((0., 0.));
        }

        let y = baba_is_float_offset(self.clock.now_unadjusted(), self.view_size.h);
        let y = round_logical_in_physical(self.scale, y);
        Point::from((0., y))
    }

    fn render_ssd<R: NiriRenderer>(
        &self,
        renderer: &mut R,
        location: Point<f64, Logical>,
        scale: Scale<f64>,
    ) -> Option<crate::render_helpers::primary_gpu_texture::PrimaryGpuTextureRenderElement> {
        let ssd = self.ssd.as_ref()?;
        let height = self.ssd_bar_height();
        if height <= 0. {
            return None;
        }

        let mut bar = self.ssd_bar_rect()?;
        bar.loc += location;

        // Top corners follow the window's geometry radius unless the style overrides it; the
        // bottom of the bar meets the client surface squarely.
        let mut radius = ssd
            .style()
            .corner_radius
            .unwrap_or_else(|| self.window.geometry_corner_radius());
        radius.bottom_left = 0.;
        radius.bottom_right = 0.;
        let radius = radius.fit_to(bar.size.w as f32, bar.size.h as f32);

        ssd.render(renderer.as_gles_renderer(), location, bar, radius, scale.x)
    }

    /// Draws the four touch corner grips for this window.
    ///
    /// The grips are two nested filled rounded rects: a dark rim under a light fill, which
    /// stays visible on light and dark window content. Pressing one tints the fill with the
    /// accent color. They only exist in the on-screen render (`ctx.show_resize_handles`),
    /// so screenshots, screencasts and the overview never show them.
    fn render_resize_handles<R: NiriRenderer>(
        &self,
        ctx: &mut RenderCtx<R>,
        location: Point<f64, Logical>,
        push: &mut dyn FnMut(TileRenderElement<R>),
    ) {
        if ctx.target != RenderTarget::Output {
            // Screenshots and screencasts never include compositor touch chrome.
            return;
        }
        if !self.resize_handles_visible.get() || !self.options.layout.touch_resize_handles {
            return;
        }
        if !self.sizing_mode.is_normal() {
            return;
        }
        // The grips are rounded; without the border shader there is nothing crisp to draw
        // them with, so skip them (same fallback as rounded blocked-out windows).
        if !BorderRenderElement::has_shader(ctx.renderer) {
            return;
        }

        let scale = Scale::from(self.scale).x as f32;
        let size = self.tile_size().to_f64();
        let top_inset = self.resize_handle_top_inset();
        let pressed = self.resize_handle_press.get();

        for (handle, rect) in ResizeHandle::grip_rects(size, top_inset) {
            let active = pressed == Some(handle);
            let rim = if active {
                Color::from_rgba8_unpremul(0x00, 0x00, 0x00, 0x6e)
            } else {
                Color::from_rgba8_unpremul(0x00, 0x00, 0x00, 0x46)
            };
            let fill = if active {
                Color::from_rgba8_unpremul(0xd0, 0xbc, 0xff, 0xe6)
            } else {
                Color::from_rgba8_unpremul(0xff, 0xff, 0xff, 0x8c)
            };

            push(filled_rounded_rect(
                location + rect.loc,
                rect.size,
                GRIP_RADIUS + 0.75,
                rim,
                scale,
            ));

            let inset = Point::from((1., 1.));
            push(filled_rounded_rect(
                location + rect.loc + inset,
                Size::from(((rect.size.w - 2.).max(0.), (rect.size.h - 2.).max(0.))),
                GRIP_RADIUS,
                fill,
                scale,
            ));
        }
    }

    fn render_inner<R: NiriRenderer>(
        &self,
        mut ctx: RenderCtx<R>,
        location: Point<f64, Logical>,
        mut xray_pos: XrayPos,
        focus_ring: bool,
        push: &mut dyn FnMut(TileRenderElement<R>),
    ) {
        let _span = tracy_client::span!("Tile::render_inner");

        if self.is_placeholder_hidden() {
            return;
        }

        let scale = Scale::from(self.scale);
        let fullscreen_progress = self.fullscreen_progress();
        let expanded_progress = self.expanded_progress();

        let win_alpha = if self.window.is_ignoring_opacity_window_rule() {
            1.
        } else {
            let alpha = self.window.rules().opacity.unwrap_or(1.).clamp(0., 1.);

            // Interpolate towards alpha = 1. at fullscreen.
            let p = fullscreen_progress as f32;
            alpha * (1. - p) + 1. * p
        };

        // This is here rather than in render_offset() because render_offset() is currently assumed
        // by the code to be temporary. So, for example, interactive move will try to "grab" the
        // tile at its current render offset and reset the render offset to zero by cancelling the
        // tile move animations. On the other hand, bob_offset() is not resettable, so adding it in
        // render_offset() would cause obvious animation glitches.
        //
        // This isn't to say that adding it here is perfect; indeed, it kind of breaks view_rect
        // passed to update_render_elements(). But, it works well enough for what it is.
        let bob_offset = self.bob_offset();
        let location = location + bob_offset;
        xray_pos = xray_pos.offset(bob_offset);

        let window_loc = self.window_loc();
        let window_size = self.window_size();
        let animated_window_size = self.animated_window_size();
        let window_render_loc = location + window_loc;
        xray_pos = xray_pos.offset(window_loc);

        let rules = self.window.rules();

        // Clip to geometry including during the fullscreen animation to help with buggy clients
        // that submit a full-sized buffer before acking the fullscreen state (Firefox).
        let clip_to_geometry = fullscreen_progress < 1. && rules.clip_to_geometry == Some(true);
        let ssd_bar = self.ssd_bar_height();
        let mut radius = self
            .window
            .geometry_corner_radius()
            .scaled_by(1. - expanded_progress as f32);
        // The titlebar covers the top of the frame. Its client-side top corners must be square
        // so that the bar and the client meet without transparent notches; only the bottom
        // corners belong to the client.
        let mut container_radius = radius;
        if ssd_bar > 0. {
            radius.top_left = 0.;
            radius.top_right = 0.;
            if let Some(ssd_style) = self.ssd_style() {
                let bar_radius = ssd_style
                    .corner_radius
                    .unwrap_or_else(|| self.window.geometry_corner_radius());
                container_radius.top_left = bar_radius.top_left;
                container_radius.top_right = bar_radius.top_right;
            }
        }
        let area = Rectangle::new(window_render_loc, animated_window_size);
        let mut bg_area = area;
        let mut bg_xray_pos = xray_pos;
        if ssd_bar > 0. {
            bg_area.loc.y -= ssd_bar;
            bg_area.size.h += ssd_bar;
            bg_xray_pos = xray_pos.offset(Point::from((0., -ssd_bar)));
        }

        // Popups go on top, whether it's resize or not.
        self.window.render_popups(
            ctx.r(),
            window_render_loc,
            scale,
            win_alpha,
            xray_pos,
            &mut |elem| push(elem.into()),
        );

        // If we're resizing, try to render a shader, or a fallback.
        let mut pushed_resize = false;
        if let Some(resize) = &self.resize_animation {
            if ResizeRenderElement::has_shader(ctx.renderer) {
                let mut ctx = ctx.as_gles();

                if let Some(texture_from) = resize.snapshot.texture(ctx.r(), scale) {
                    let mut window_elements = Vec::new();
                    self.window.render_normal(
                        ctx.r(),
                        Point::from((0., 0.)),
                        scale,
                        1.,
                        &mut |elem| window_elements.push(elem),
                    );

                    let current = resize
                        .offscreen
                        .render(ctx.renderer, scale, &window_elements)
                        .map_err(|err| warn!("error rendering window to texture: {err:?}"))
                        .ok();

                    // Clip blocked-out resizes unconditionally because they use solid color render
                    // elements.
                    let clip_to_geometry =
                        if ctx.target.should_block_out(resize.snapshot.block_out_from)
                            && ctx.target.should_block_out(rules.block_out_from)
                        {
                            true
                        } else {
                            clip_to_geometry
                        };

                    if let Some((elem_current, _sync_point, mut data)) = current {
                        let texture_current = elem_current.texture().clone();
                        // The offset and size are computed in physical pixels and converted to
                        // logical with the same `scale`, so converting them back with rounding
                        // inside the geometry() call gives us the same physical result back.
                        let texture_current_geo = elem_current.geometry(scale);

                        let elem = ResizeRenderElement::new(
                            area,
                            scale,
                            texture_from.clone(),
                            resize.snapshot.size,
                            (texture_current, texture_current_geo),
                            window_size,
                            resize.anim.value() as f32,
                            resize.anim.clamped_value().clamp(0., 1.) as f32,
                            radius,
                            clip_to_geometry,
                            win_alpha,
                        );

                        // We're drawing the resize shader, not the offscreen directly.
                        data.id = elem.id().clone();

                        // This is not a problem for split popups as the code will look for them by
                        // original id when it doesn't find them on the offscreen.
                        self.window.set_offscreen_data(Some(data));
                        push(elem.into());
                        pushed_resize = true;
                    }
                }
            }

            if !pushed_resize {
                let fallback_buffer = SolidColorBuffer::new(area.size, [1., 0., 0., 1.]);
                let elem = SolidColorRenderElement::from_buffer(
                    &fallback_buffer,
                    area.loc,
                    win_alpha,
                    Kind::Unspecified,
                );
                push(elem.into());
                pushed_resize = true;
            }
        }

        // If we're not resizing, render the window itself.
        let has_border_shader = BorderRenderElement::has_shader(ctx.renderer);
        if !pushed_resize {
            let geo = Rectangle::new(window_render_loc, window_size);
            let radius = radius.fit_to(window_size.w as f32, window_size.h as f32);

            let clip_shader = ClippedSurfaceRenderElement::shader(ctx.renderer).cloned();
            let clip = |elem| match elem {
                LayoutElementRenderElement::Wayland(elem) => {
                    // If we should clip to geometry, render a clipped window.
                    if clip_to_geometry {
                        if let Some(shader) = clip_shader.clone() {
                            if ClippedSurfaceRenderElement::will_clip(
                                elem.inner(),
                                scale,
                                geo,
                                radius,
                            ) {
                                let content = elem.content();
                                return ClippedSurfaceRenderElement::new(
                                    elem.into_inner(),
                                    scale,
                                    geo,
                                    shader.clone(),
                                    radius,
                                    content,
                                )
                                .into();
                            }
                        }
                    }

                    // Otherwise, render it normally.
                    LayoutElementRenderElement::Wayland(elem).into()
                }
                LayoutElementRenderElement::SolidColor(elem) => {
                    // In this branch we're rendering a blocked-out window with a solid
                    // color. We need to render it with a rounded corner shader even if
                    // clip_to_geometry is false, because in this case we're assuming that
                    // the unclipped window CSD already has corners rounded to the
                    // user-provided radius, so our blocked-out rendering should match that
                    // radius.
                    if radius != CornerRadius::default() && has_border_shader {
                        return BorderRenderElement::new(
                            geo.size,
                            Rectangle::from_size(geo.size),
                            GradientInterpolation::default(),
                            Color::from_color32f(elem.color()),
                            Color::from_color32f(elem.color()),
                            0.,
                            Rectangle::from_size(geo.size),
                            0.,
                            radius,
                            scale.x as f32,
                            1.,
                        )
                        .with_location(geo.loc)
                        .into();
                    }

                    // Otherwise, render the solid color as is.
                    LayoutElementRenderElement::SolidColor(elem).into()
                }
                elem @ LayoutElementRenderElement::BackgroundEffect(_) => {
                    // This is only used on popups for now. If subsurface blur is implemented, this
                    // will need to be handled somehow.
                    error!("background effect clipping is unimplemented");
                    elem.into()
                }
                elem @ LayoutElementRenderElement::Popup(_) => elem.into(),
            };

            if clip_to_geometry && clip_shader.is_some() {
                let damage = self.rounded_corner_damage.render(geo);
                push(damage.into());
            }

            self.window
                .render_normal(ctx.r(), window_render_loc, scale, win_alpha, &mut |elem| {
                    push(clip(elem))
                });
        }

        // Compositor-drawn titlebar on top of the client surface. Keep drawing it during
        // maximize/unmaximize resizes; otherwise the client shader briefly exposes the bare
        // window background where the bar should be.
        if let Some(elem) = self.render_ssd(ctx.renderer, location, scale) {
            push(elem.into());
        }

        self.render_resize_handles(&mut ctx, location, push);

        if fullscreen_progress > 0. {
            let alpha = fullscreen_progress as f32;

            // During the un/fullscreen animation, render a border element in order to use the
            // animated corner radius.
            if fullscreen_progress < 1. && has_border_shader {
                let border_width = self.visual_border_width().unwrap_or(0.);
                let radius = self
                    .window
                    .geometry_corner_radius()
                    .expanded_by(border_width as f32)
                    .scaled_by(1. - expanded_progress as f32);

                let size = self.fullscreen_backdrop.size();
                let color = self.fullscreen_backdrop.color();
                let elem = BorderRenderElement::new(
                    size,
                    Rectangle::from_size(size),
                    GradientInterpolation::default(),
                    Color::from_color32f(color),
                    Color::from_color32f(color),
                    0.,
                    Rectangle::from_size(size),
                    0.,
                    radius,
                    scale.x as f32,
                    alpha,
                )
                .with_location(location);
                push(elem.into());
            } else {
                let elem = SolidColorRenderElement::from_buffer(
                    &self.fullscreen_backdrop,
                    location,
                    alpha,
                    Kind::Unspecified,
                );
                push(elem.into());
            }
        }

        if let Some(width) = self.visual_border_width() {
            self.border.render(
                ctx.renderer,
                location + Point::from((width, width)),
                &mut |elem| push(elem.into()),
            );
        }

        // Hide the focus ring when maximized/fullscreened. It's not normally visible anyway due to
        // being outside the monitor or obscured by a solid colored bar, but it is visible under
        // semitransparent bars in maximized state (which is a bit weird) and in the overview (also
        // a bit weird).
        if focus_ring && expanded_progress < 1. {
            self.focus_ring
                .render(ctx.renderer, location, &mut |elem| push(elem.into()));
        }

        if expanded_progress < 1. {
            self.shadow
                .render(ctx.renderer, location, &mut |elem| push(elem.into()));
        }

        let surface_anim_scale = animated_window_size / window_size;
        self.window.render_background_effect(
            ctx.as_gles(),
            bg_area,
            self.scale,
            clip_to_geometry,
            surface_anim_scale,
            container_radius,
            bg_xray_pos,
            &mut |elem| push(elem.into()),
        );
    }

    pub fn render<R: NiriRenderer>(
        &self,
        ctx: RenderCtx<R>,
        location: Point<f64, Logical>,
        xray_pos: XrayPos,
        focus_ring: bool,
        push: &mut dyn FnMut(TileRenderElement<R>),
    ) {
        self.render_inner_or_animated(ctx, location, xray_pos, focus_ring, true, push);
    }

    fn render_inner_or_animated<R: NiriRenderer>(
        &self,
        mut ctx: RenderCtx<R>,
        location: Point<f64, Logical>,
        xray_pos: XrayPos,
        focus_ring: bool,
        apply_open_anim: bool,
        push: &mut dyn FnMut(TileRenderElement<R>),
    ) {
        if ctx.target.should_hide(self.window.rules().block_out_from) {
            return;
        }

        let _span = tracy_client::span!("Tile::render");
        if self.minimize_animation_hidden {
            return;
        }
        if self.is_placeholder_hidden() {
            // Zero elements: not even the border, shadow, blur or SSD titlebar.
            return;
        }

        let scale = Scale::from(self.scale);
        let apply_touch_preview = apply_open_anim
            && self.touch_gesture_preview.is_some()
            && self.touch_gesture_progress > 0.;
        let location = if apply_touch_preview {
            location + self.touch_gesture_offset
        } else {
            location
        };

        let tile_alpha = self
            .alpha_animation
            .as_ref()
            .map_or(1., |alpha| alpha.anim.clamped_value()) as f32
            * if apply_touch_preview {
                self.touch_gesture_alpha as f32
            } else {
                1.
            };

        let mut pushed = false;
        self.window().set_offscreen_data(None);

        if apply_open_anim {
            if let Some(open) = &self.open_animation {
                let mut ctx = ctx.as_gles();
                let mut elements = Vec::new();
                self.render_inner(
                    ctx.r(),
                    Point::new(0., 0.),
                    xray_pos,
                    focus_ring,
                    &mut |elem| elements.push(elem),
                );
                match open.render(
                    ctx.renderer,
                    &elements,
                    self.animated_tile_size(),
                    location,
                    scale,
                    tile_alpha,
                ) {
                    Ok((elem, data)) => {
                        self.window().set_offscreen_data(Some(data));
                        push(elem.into());
                        pushed = true;
                    }
                    Err(err) => {
                        warn!("error rendering window opening animation: {err:?}");
                    }
                }
            }
        }
        if !pushed {
            if let Some(alpha) = &self.alpha_animation {
                let mut ctx = ctx.as_gles();
                let mut elements = Vec::new();
                self.render_inner(
                    ctx.r(),
                    Point::new(0., 0.),
                    xray_pos,
                    focus_ring,
                    &mut |elem| elements.push(elem),
                );
                match alpha.offscreen.render(ctx.renderer, scale, &elements) {
                    Ok((elem, _sync, data)) => {
                        let offset = elem.offset();
                        let elem = elem.with_alpha(tile_alpha).with_offset(location + offset);

                        self.window().set_offscreen_data(Some(data));
                        push(elem.into());
                        pushed = true;
                    }
                    Err(err) => {
                        warn!("error rendering tile to offscreen for alpha animation: {err:?}");
                    }
                }
            }
        }

        if !pushed && apply_touch_preview {
            let mut ctx = ctx.as_gles();
            let mut elements = Vec::new();
            self.render_inner(
                ctx.r(),
                Point::new(0., 0.),
                xray_pos,
                focus_ring,
                &mut |elem| elements.push(elem),
            );
            match self
                .touch_gesture_offscreen
                .render(ctx.renderer, scale, &elements)
            {
                Ok((elem, _sync, data)) => {
                    let offset = elem.offset();
                    let elem = elem.with_alpha(tile_alpha).with_offset(location + offset);
                    let tile_size = self.animated_tile_size();
                    let pivot = Point::from((
                        tile_size.w * self.touch_gesture_pivot_frac.x,
                        tile_size.h * self.touch_gesture_pivot_frac.y,
                    ));
                    let origin = (location + pivot).to_physical_precise_round(scale);
                    let elem =
                        RescaleRenderElement::from_element(elem, origin, self.touch_gesture_scale);

                    self.window().set_offscreen_data(Some(data));
                    push(TileRenderElement::RescaledOffscreen(elem));
                    pushed = true;
                }
                Err(err) => {
                    warn!("error rendering tile to offscreen for touch gesture preview: {err:?}");
                }
            }
        }

        if !pushed {
            self.render_inner(ctx, location, xray_pos, focus_ring, &mut |elem| push(elem));
        }
    }

    pub fn store_unmap_snapshot_if_empty(
        &mut self,
        renderer: &mut GlesRenderer,
        xray: Option<&mut Xray>,
        xray_has_blocked_out_layers: bool,
        xray_pos: XrayPos,
    ) {
        if self.unmap_snapshot.is_some() {
            return;
        }

        self.unmap_snapshot =
            Some(self.render_snapshot(renderer, xray, xray_has_blocked_out_layers, xray_pos));
    }

    fn render_snapshot(
        &self,
        renderer: &mut GlesRenderer,
        mut xray: Option<&mut Xray>,
        xray_has_blocked_out_layers: bool,
        xray_pos: XrayPos,
    ) -> TileRenderSnapshot {
        let _span = tracy_client::span!("Tile::render_snapshot");

        let mut contents = Vec::new();
        self.render_inner_or_animated(
            RenderCtx {
                target: RenderTarget::Output,
                renderer,
                xray: xray.as_deref(),
            },
            Point::from((0., 0.)),
            xray_pos,
            false,
            false,
            &mut |elem| contents.push(elem),
        );

        let mut contents_with_blocked_out_bg = None;

        // Do a bit of pointer surgery on Xray.
        //
        // The idea is to avoid the combinatorial combination of rendering snapshots for target
        // (Output, Screencast) × Xray target (Output, Screencast, ScreenCapture).
        //
        // Our main goals:
        // - Everything must look unblocked for RenderTarget::Output.
        // - If anything is potentially blocked-out, it must not show up on any screen capture.
        //
        // Right above we rendered a fully-unblocked snapshot for the Output, so that's covered.
        //
        // Next, *only if Xray has any blocked-out surfaces* (which is a rare case), we will render
        // a snapshot where the window itself is unblocked, but the Xray background is blocked. To
        // do this, we swap the Output target buffers in Xray with the Screencast target buffers
        // (which were prepared for us higher up the stack).
        //
        // Finally, we render a fully blocked-out snapshot. If Xray has blocked-out surfaces, then
        // Xray's Screencast buffers are already filled-in, but if not, then we swap in the Output
        // buffers, to avoid an extra render. This is safe since we know there are no blocked
        // surfaces there.
        let output_idx = RenderTarget::Output as usize;
        let screencast_idx = RenderTarget::Screencast as usize;
        let mut screencast_background = None;
        let mut screencast_backdrop = None;
        let mut output_background = None;
        let mut output_backdrop = None;
        if let Some(xray) = &mut xray {
            screencast_background = Some(Rc::clone(&xray.background[screencast_idx]));
            screencast_backdrop = Some(Rc::clone(&xray.backdrop[screencast_idx]));
            output_background = Some(Rc::clone(&xray.background[output_idx]));
            output_backdrop = Some(Rc::clone(&xray.backdrop[output_idx]));

            if xray_has_blocked_out_layers {
                xray.background[output_idx] = screencast_background.clone().unwrap();
                xray.backdrop[output_idx] = screencast_backdrop.clone().unwrap();

                let mut contents = Vec::new();
                self.render_inner_or_animated(
                    RenderCtx {
                        target: RenderTarget::Output,
                        renderer,
                        xray: Some(xray),
                    },
                    Point::from((0., 0.)),
                    xray_pos,
                    false,
                    false,
                    &mut |elem| contents.push(elem),
                );
                contents_with_blocked_out_bg = Some(contents);
            } else {
                xray.background[screencast_idx] = output_background.clone().unwrap();
                xray.backdrop[screencast_idx] = output_backdrop.clone().unwrap();
            }
        }

        // A bit of a hack to render blocked out as for screencast, but I think it's fine here.
        let mut blocked_out_contents = Vec::new();
        self.render_inner_or_animated(
            RenderCtx {
                target: RenderTarget::Screencast,
                renderer,
                xray: xray.as_deref(),
            },
            Point::from((0., 0.)),
            xray_pos,
            false,
            false,
            &mut |elem| blocked_out_contents.push(elem),
        );

        // Put everything back to normal.
        if let Some(xray) = &mut xray {
            if xray_has_blocked_out_layers {
                xray.background[output_idx] = output_background.take().unwrap();
                xray.backdrop[output_idx] = output_backdrop.take().unwrap();
            } else {
                xray.background[screencast_idx] = screencast_background.take().unwrap();
                xray.backdrop[screencast_idx] = screencast_backdrop.take().unwrap();
            }
        }

        RenderSnapshot {
            contents,
            contents_with_blocked_out_bg,
            blocked_out_contents,
            block_out_from: self.window.rules().block_out_from,
            size: self.animated_tile_size(),
            texture: Default::default(),
            texture_with_blocked_out_bg: Default::default(),
            blocked_out_texture: Default::default(),
        }
    }

    pub fn take_unmap_snapshot(&mut self) -> Option<TileRenderSnapshot> {
        self.unmap_snapshot.take()
    }

    pub fn border(&self) -> &FocusRing {
        &self.border
    }

    pub fn focus_ring(&self) -> &FocusRing {
        &self.focus_ring
    }

    pub fn options(&self) -> &Rc<Options> {
        &self.options
    }

    #[cfg(test)]
    pub fn view_size(&self) -> Size<f64, Logical> {
        self.view_size
    }

    #[cfg(test)]
    pub fn verify_invariants(&self) {
        use approx::assert_abs_diff_eq;

        assert_eq!(self.sizing_mode, self.window.sizing_mode());

        let scale = self.scale;
        let size = self.tile_size();
        let rounded = size.to_physical_precise_round(scale).to_logical(scale);
        assert_abs_diff_eq!(size.w, rounded.w, epsilon = 1e-5);
        assert_abs_diff_eq!(size.h, rounded.h, epsilon = 1e-5);
    }
}

/// A filled rounded rectangle for compositor chrome, drawn with the border shader.
///
/// A zero border width fills the whole rounded area (same call shape as the blocked-out
/// window path above).
fn filled_rounded_rect<R: NiriRenderer>(
    location: Point<f64, Logical>,
    size: Size<f64, Logical>,
    radius: f32,
    color: Color,
    scale: f32,
) -> TileRenderElement<R> {
    BorderRenderElement::new(
        size,
        Rectangle::from_size(size),
        GradientInterpolation::default(),
        color,
        color,
        0.,
        Rectangle::from_size(size),
        0.,
        CornerRadius::from(radius),
        scale,
        1.,
    )
    .with_location(location)
    .into()
}
