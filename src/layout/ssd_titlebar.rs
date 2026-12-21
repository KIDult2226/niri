//! Compositor-drawn titlebar for windows that opt in with `window-rule { ssd-titlebar true }`.
//!
//! The bar occupies the top of the tile: the client is configured with a shorter height and
//! positioned below the bar, so nothing is covered. Fullscreen windows never get one; the whole
//! tile height goes back to the client.
//!
//! The bar is rasterized as one cairo texture (rounded background, hairline border, title text
//! and geometric button glyphs) and cached until its visual state changes, including the
//! quantized focus/hover/press animation progress. One texture per state keeps the draw path
//! cheap and the anti-aliasing crisp.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use niri_config::{Color, CornerRadius, SsdButtonKind, SsdTitleAlignment, SsdTitlebar};
use pangocairo::cairo::{self, ImageSurface};
use pangocairo::pango::{self, FontDescription};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::reexports::gbm::Format as Fourcc;
use smithay::utils::{Logical, Point, Rectangle, Scale, Size, Transform};

use crate::animation::Clock;
use crate::render_helpers::primary_gpu_texture::PrimaryGpuTextureRenderElement;
use crate::render_helpers::texture::{TextureBuffer, TextureRenderElement};

/// One titlebar control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SsdButton {
    Minimize,
    Maximize,
    Snap,
    Close,
}

impl SsdButton {
    pub fn from_kind(kind: SsdButtonKind) -> Self {
        match kind {
            SsdButtonKind::Minimize => Self::Minimize,
            SsdButtonKind::Maximize => Self::Maximize,
            SsdButtonKind::Snap => Self::Snap,
            SsdButtonKind::Close => Self::Close,
        }
    }

    pub fn kind(self) -> SsdButtonKind {
        match self {
            Self::Minimize => SsdButtonKind::Minimize,
            Self::Maximize => SsdButtonKind::Maximize,
            Self::Snap => SsdButtonKind::Snap,
            Self::Close => SsdButtonKind::Close,
        }
    }
}

/// What part of the bar a point lands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SsdHit {
    /// The empty part of the bar: drag to move, double-click to maximize.
    Title,
    /// A button.
    Button(SsdButton),
}

impl SsdHit {
    /// The button under the point, if the point is on one.
    pub fn button(self) -> Option<SsdButton> {
        match self {
            Self::Button(button) => Some(button),
            Self::Title => None,
        }
    }
}

/// The bar's rectangle inside a tile of `tile_size`.
pub fn bar_rect(tile_size: Size<f64, Logical>, style: &SsdTitlebar) -> Rectangle<f64, Logical> {
    bar_rect_inset(tile_size, style, 0.)
}

/// The bar's rectangle inside a tile, inset by the window border.
///
/// Keeping the bar inside the border makes it share the client's width; together with the
/// border this forms one KDE-style server-side decoration frame instead of a full-tile strip
/// sitting outside the client.
pub fn bar_rect_inset(
    tile_size: Size<f64, Logical>,
    style: &SsdTitlebar,
    border: f64,
) -> Rectangle<f64, Logical> {
    let border = border.max(0.);
    let width = (tile_size.w - border * 2.).max(0.);
    Rectangle::new(
        Point::from((border, border)),
        Size::from((width, style.height)),
    )
}

/// Button rectangles, laid out from the trailing edge, in the configured order.
pub fn button_rects(
    bar: Rectangle<f64, Logical>,
    style: &SsdTitlebar,
) -> Vec<(SsdButton, Rectangle<f64, Logical>)> {
    let mut rects = Vec::with_capacity(style.buttons.0.len());
    let size = style.button_size.min(bar.size.h).max(1.);
    let mut right = bar.loc.x + bar.size.w - style.padding;

    for kind in style.buttons.0.iter().rev() {
        let x = right - size;
        if x < bar.loc.x {
            break;
        }
        let y = bar.loc.y + (bar.size.h - size) / 2.;
        rects.push((
            SsdButton::from_kind(*kind),
            Rectangle::new(Point::from((x, y)), Size::from((size, size))),
        ));
        right = x - style.button_spacing;
    }

    rects.reverse();
    rects
}

/// Hit test a point given in tile-local coordinates.
pub fn hit(
    tile_size: Size<f64, Logical>,
    style: &SsdTitlebar,
    point: Point<f64, Logical>,
) -> Option<SsdHit> {
    let bar = bar_rect(tile_size, style);
    if !bar.contains(point) {
        return None;
    }

    for (button, rect) in button_rects(bar, style) {
        if rect.contains(point) {
            return Some(SsdHit::Button(button));
        }
    }

    Some(SsdHit::Title)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn mix_color(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0., 1.);
    Color::new_unpremul(
        lerp(a.r, b.r, t),
        lerp(a.g, b.g, t),
        lerp(a.b, b.b, t),
        lerp(a.a, b.a, t),
    )
}

fn set_source(cr: &cairo::Context, color: Color, alpha: f32) {
    cr.set_source_rgba(
        f64::from(color.r),
        f64::from(color.g),
        f64::from(color.b),
        f64::from(color.a) * f64::from(alpha.clamp(0., 1.)),
    );
}

fn rounded_bar_path(
    cr: &cairo::Context,
    width: f64,
    height: f64,
    radius: CornerRadius,
    scale: f64,
) {
    let tl = f64::from(radius.top_left).max(0.) * scale;
    let tr = f64::from(radius.top_right).max(0.) * scale;
    let bl = f64::from(radius.bottom_left).max(0.) * scale;
    let br = f64::from(radius.bottom_right).max(0.) * scale;

    cr.new_sub_path();
    cr.arc(width - tr, tr, tr, -std::f64::consts::FRAC_PI_2, 0.);
    cr.arc(width - br, height - br, br, 0., std::f64::consts::FRAC_PI_2);
    cr.arc(
        bl,
        height - bl,
        bl,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    cr.arc(tl, tl, tl, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
    cr.close_path();
}

/// Per-tile titlebar state: style, text, interaction and the rasterized cache.
///
/// The tile renders through `&self`, so interaction state lives in `Cell`s and is read back as
/// an interpolated value at the current clock time. `Duration::ZERO` never appears as a start
/// time, so `Option` is not needed.
#[derive(Debug)]
pub struct SsdTitlebarState {
    style: Rc<SsdTitlebar>,
    /// Bumped whenever the style is replaced, to invalidate the texture cache.
    style_epoch: u64,
    clock: Clock,
    focus: Fade,
    urgent: Fade,
    hover: Cell<Fade>,
    hover_button: Cell<Option<SsdButton>>,
    pressed: Cell<Fade>,
    pressed_button: Cell<Option<SsdButton>>,
    maximized: Cell<bool>,
    title: RefCell<String>,
    cache: RefCell<Option<CacheKey>>,
    cache_element: RefCell<Option<PrimaryGpuTextureRenderElement>>,
}

/// A time-based 0..1 fade with an ease-out curve.
#[derive(Debug, Clone, Copy)]
struct Fade {
    from: f64,
    to: f64,
    start: Duration,
    duration: Duration,
}

impl Fade {
    const ZERO: Self = Self {
        from: 0.,
        to: 0.,
        start: Duration::ZERO,
        duration: Duration::ZERO,
    };

    fn at(now: Duration, from: f64, to: f64, duration: Duration) -> Self {
        Self {
            from,
            to,
            start: now,
            duration,
        }
    }

    fn value(&self, now: Duration) -> f64 {
        if self.duration.is_zero() {
            return self.to;
        }
        let elapsed = now.saturating_sub(self.start).as_secs_f64();
        let t = (elapsed / self.duration.as_secs_f64()).clamp(0., 1.);
        self.from + (self.to - self.from) * (1. - (1. - t).powi(3))
    }

    fn is_done(&self, now: Duration) -> bool {
        self.duration.is_zero() || now >= self.start + self.duration
    }
}

#[derive(Debug, PartialEq)]
struct CacheKey {
    style_epoch: u64,
    scale_bits: u64,
    width: i32,
    height: i32,
    radius: [i32; 4],
    title: String,
    focus: i32,
    urgent: i32,
    hover: Option<SsdButton>,
    hover_q: i32,
    pressed: Option<SsdButton>,
    press_q: i32,
    maximized: bool,
}

const QUANT: f64 = 12.;

impl SsdTitlebarState {
    pub fn new(
        clock: Clock,
        style: Rc<SsdTitlebar>,
        title: String,
        focused: bool,
        urgent: bool,
        maximized: bool,
    ) -> Self {
        let now = clock.now();
        let focus_target = focused as u8 as f64;
        let urgent_target = urgent as u8 as f64;
        Self {
            style,
            style_epoch: 0,
            clock,
            focus: Fade::at(now, focus_target, focus_target, Duration::ZERO),
            urgent: Fade::at(now, urgent_target, urgent_target, Duration::ZERO),
            hover: Cell::new(Fade::ZERO),
            hover_button: Cell::new(None),
            pressed: Cell::new(Fade::ZERO),
            pressed_button: Cell::new(None),
            maximized: Cell::new(maximized),
            title: RefCell::new(title),
            cache: RefCell::new(None),
            cache_element: RefCell::new(None),
        }
    }

    fn duration(&self) -> Duration {
        Duration::from_millis(u64::from(self.style.animation_ms))
    }

    pub fn update_style(&mut self, style: Rc<SsdTitlebar>) {
        if !Rc::ptr_eq(&self.style, &style) {
            self.style = style;
            self.style_epoch = self.style_epoch.wrapping_add(1);
            *self.cache.borrow_mut() = None;
        }
    }

    pub fn style(&self) -> &SsdTitlebar {
        &self.style
    }

    pub fn bar_height(&self) -> f64 {
        self.style.height
    }

    pub fn set_title(&self, title: &str) {
        let mut current = self.title.borrow_mut();
        if current.as_str() != title {
            current.clear();
            current.push_str(title);
        }
    }

    pub fn set_focused(&mut self, focused: bool) {
        let target = focused as u8 as f64;
        if (self.focus.to - target).abs() > f64::EPSILON {
            let now = self.clock.now();
            let value = self.focus.value(now);
            self.focus = Fade::at(now, value, target, self.duration());
        }
    }

    pub fn set_urgent(&mut self, urgent: bool) {
        let target = urgent as u8 as f64;
        if (self.urgent.to - target).abs() > f64::EPSILON {
            let now = self.clock.now();
            let value = self.urgent.value(now);
            self.urgent = Fade::at(now, value, target, self.duration());
        }
    }

    pub fn set_maximized(&self, maximized: bool) {
        self.maximized.set(maximized);
    }

    pub fn set_hover(&self, hover: Option<SsdButton>) {
        if self.hover_button.get() == hover {
            return;
        }
        let now = self.clock.now();
        let value = self.hover.get().value(now);
        self.hover_button.set(hover);
        self.hover.set(Fade::at(
            now,
            value,
            if hover.is_some() { 1. } else { 0. },
            self.duration(),
        ));
    }

    pub fn set_pressed(&self, pressed: Option<SsdButton>) {
        if self.pressed_button.get() == pressed {
            return;
        }
        let now = self.clock.now();
        let value = self.pressed.get().value(now);
        self.pressed_button.set(pressed);
        self.pressed.set(Fade::at(
            now,
            value,
            if pressed.is_some() { 1. } else { 0. },
            self.duration(),
        ));
    }

    pub fn hovered(&self) -> Option<SsdButton> {
        self.hover_button.get()
    }

    pub fn pressed(&self) -> Option<SsdButton> {
        self.pressed_button.get()
    }

    pub fn are_animations_ongoing(&self) -> bool {
        let now = self.clock.now();
        !self.focus.is_done(now)
            || !self.urgent.is_done(now)
            || !self.hover.get().is_done(now)
            || !self.pressed.get().is_done(now)
    }

    /// Render (or reuse) the bar at `location`, sized to `bar`.
    pub fn render(
        &self,
        renderer: &mut GlesRenderer,
        location: Point<f64, Logical>,
        bar: Rectangle<f64, Logical>,
        radius: CornerRadius,
        scale: f64,
    ) -> Option<PrimaryGpuTextureRenderElement> {
        let now = self.clock.now();
        let key = CacheKey {
            style_epoch: self.style_epoch,
            scale_bits: scale.to_bits(),
            width: bar.size.w.round() as i32,
            height: bar.size.h.round() as i32,
            radius: [
                radius.top_left as i32,
                radius.top_right as i32,
                radius.bottom_left as i32,
                radius.bottom_right as i32,
            ],
            title: self.title.borrow().clone(),
            focus: (self.focus.value(now) * QUANT) as i32,
            urgent: (self.urgent.value(now) * QUANT) as i32,
            hover: self.hover_button.get(),
            hover_q: (self.hover.get().value(now) * QUANT) as i32,
            pressed: self.pressed_button.get(),
            press_q: (self.pressed.get().value(now) * QUANT) as i32,
            maximized: self.maximized.get(),
        };

        let mut cache = self.cache.borrow_mut();
        let mut element = self.cache_element.borrow_mut();
        if cache.as_ref() != Some(&key) {
            *element = rasterize(renderer, &key, &self.style, bar.size, radius, scale)
                .map_err(|err| warn!("error rendering SSD titlebar: {err:?}"))
                .ok()
                .map(|buffer| {
                    PrimaryGpuTextureRenderElement(TextureRenderElement::from_texture_buffer(
                        buffer,
                        location,
                        1.,
                        None,
                        None,
                        Kind::Unspecified,
                    ))
                });
            *cache = Some(key);
        }

        // The texture is cached across frames, but scrolling and window movement change the
        // bar location. Re-place the cached element every frame instead of returning the stale
        // first-render location.
        element
            .clone()
            .map(|elem| PrimaryGpuTextureRenderElement(elem.0.with_location(bar.loc)))
    }
}

fn rasterize(
    renderer: &mut GlesRenderer,
    key: &CacheKey,
    style: &SsdTitlebar,
    size: Size<f64, Logical>,
    radius: CornerRadius,
    scale: f64,
) -> anyhow::Result<TextureBuffer<GlesTexture>> {
    const QUANT: f32 = 12.;
    let focus = key.focus as f32 / QUANT;
    let urgent = key.urgent as f32 / QUANT;
    let hover = key.hover_q as f32 / QUANT;
    let press = key.press_q as f32 / QUANT;

    let width = (size.w * scale).round().max(1.) as i32;
    let height = (size.h * scale).round().max(1.) as i32;

    let surface = ImageSurface::create(cairo::Format::ARgb32, width, height)?;
    let cr = cairo::Context::new(&surface)?;
    cr.set_antialias(cairo::Antialias::Best);

    let w = f64::from(width);
    let h = f64::from(height);

    // Background: inactive -> active, then toward urgent.
    let background = mix_color(style.inactive_background, style.active_background, focus);
    let background = mix_color(background, style.urgent_background, urgent);
    rounded_bar_path(&cr, w, h, radius, scale);
    set_source(&cr, background, 1.);
    cr.fill()?;

    // Hairline around the bar.
    let border = mix_color(style.inactive_border, style.active_border, focus);
    set_source(&cr, border, 1.);
    let line = scale.max(1.);
    cr.set_line_width(line);
    cr.save()?;
    cr.translate(line / 2., line / 2.);
    rounded_bar_path(&cr, (w - line).max(1.), (h - line).max(1.), radius, scale);
    cr.restore()?;
    cr.stroke()?;

    // Focus accent along the top edge.
    if focus > 0.001 {
        set_source(&cr, style.primary, focus);
        cr.set_line_width((scale * 2.).max(1.));
        cr.move_to(0., scale);
        cr.line_to(w, scale);
        cr.stroke()?;
    }

    // Buttons.
    let logical_bar = Rectangle::new(Point::from((0., 0.)), size);
    let buttons = button_rects(logical_bar, style);
    let glyph = if focus > 0.5 {
        style.active_icon
    } else {
        style.inactive_icon
    };

    for (button, rect) in &buttons {
        let x = rect.loc.x * scale;
        let y = rect.loc.y * scale;
        let bw = rect.size.w * scale;
        let bh = rect.size.h * scale;
        let cx = x + bw / 2.;
        let cy = y + bh / 2.;

        let is_pressed = key.pressed == Some(*button);
        let is_hover = key.hover == Some(*button);
        let highlight = if is_pressed {
            press
        } else if is_hover {
            hover
        } else {
            0.
        };

        if highlight > 0.001 {
            let radius = (bw.min(bh) * 0.32) as f64;
            cr.new_sub_path();
            cr.arc(
                x + bw - radius,
                y + radius,
                radius,
                -std::f64::consts::FRAC_PI_2,
                0.,
            );
            cr.arc(
                x + bw - radius,
                y + bh - radius,
                radius,
                0.,
                std::f64::consts::FRAC_PI_2,
            );
            cr.arc(
                x + radius,
                y + bh - radius,
                radius,
                std::f64::consts::FRAC_PI_2,
                std::f64::consts::PI,
            );
            cr.arc(
                x + radius,
                y + radius,
                radius,
                std::f64::consts::PI,
                1.5 * std::f64::consts::PI,
            );
            cr.close_path();
            let tint = if *button == SsdButton::Close {
                style.danger
            } else {
                style.hover
            };
            set_source(&cr, tint, highlight);
            cr.fill()?;

            // A clear hover/press outline: the configured hover tint alone is too subtle at
            // small button sizes, especially on touch.
            let outline = (scale).max(1.);
            set_source(
                &cr,
                if focus > 0.5 {
                    style.active_text
                } else {
                    style.inactive_text
                },
                highlight * 0.35,
            );
            cr.set_line_width(outline);
            cr.rectangle(
                x + outline / 2.,
                y + outline / 2.,
                (bw - outline).max(1.),
                (bh - outline).max(1.),
            );
            cr.stroke()?;
        }

        let size_glyph = (bw.min(bh) * 0.42).max(3.);
        let half = size_glyph / 2.;
        let line = (f64::from(style.icon_width) * scale).max(1.);
        cr.set_line_width(line);
        cr.set_line_cap(cairo::LineCap::Round);
        let color = if *button == SsdButton::Close && highlight > 0.5 && is_pressed {
            style.danger
        } else if *button == SsdButton::Snap && focus > 0.5 {
            style.primary
        } else {
            glyph
        };
        set_source(&cr, color, 1.);

        match *button {
            SsdButton::Minimize => {
                cr.move_to(cx - half, cy);
                cr.line_to(cx + half, cy);
                cr.stroke()?;
            }
            SsdButton::Maximize if key.maximized => {
                let r = size_glyph * 0.62;
                cr.rectangle(cx - r / 2., cy - r / 2., r, r);
                cr.stroke()?;
                cr.move_to(cx - r / 2. - line, cy - r / 2. + size_glyph * 0.22);
                cr.line_to(cx + r / 2. - line, cy - r / 2. + size_glyph * 0.22);
                cr.stroke()?;
            }
            SsdButton::Maximize => {
                cr.rectangle(cx - half, cy - half, size_glyph, size_glyph);
                cr.stroke()?;
            }
            SsdButton::Snap => {
                cr.rectangle(cx - half, cy - half, size_glyph, size_glyph);
                cr.stroke()?;
                cr.move_to(cx, cy - half);
                cr.line_to(cx, cy + half);
                cr.stroke()?;
                cr.move_to(cx - half, cy);
                cr.line_to(cx + half, cy);
                cr.stroke()?;
            }
            SsdButton::Close => {
                let r = size_glyph * 0.4;
                cr.move_to(cx - r, cy - r);
                cr.line_to(cx + r, cy + r);
                cr.stroke()?;
                cr.move_to(cx + r, cy - r);
                cr.line_to(cx - r, cy + r);
                cr.stroke()?;
            }
        }
    }

    // Title.
    if !key.title.is_empty() {
        let text_color = mix_color(style.inactive_text, style.active_text, focus);
        let padding = f64::from(style.padding) * scale;
        let lead = padding;
        let trail = buttons
            .first()
            .map(|(_, rect)| rect.loc.x * scale - padding)
            .unwrap_or(w - padding);
        let available = (trail - lead).max(1.);

        let mut font = FontDescription::from_string(&style.font);
        font.set_absolute_size(font.size() as f64 * scale);

        let layout = pangocairo::functions::create_layout(&cr);
        layout.context().set_round_glyph_positions(false);
        layout.set_font_description(Some(&font));
        layout.set_text(&key.title);
        layout.set_width((available * f64::from(pango::SCALE)) as i32);
        layout.set_ellipsize(pango::EllipsizeMode::End);
        layout.set_single_paragraph_mode(true);

        let (text_w, text_h) = layout.pixel_size();
        let x = match style.title_alignment {
            SsdTitleAlignment::Left => lead,
            SsdTitleAlignment::Center => lead + (available - f64::from(text_w)) / 2.,
        };
        let y = (h - f64::from(text_h)) / 2.;
        cr.move_to(x.max(lead), y);
        set_source(&cr, text_color, 1.);
        pangocairo::functions::show_layout(&cr, &layout);
    }

    drop(cr);
    let data = surface
        .take_data()
        .map_err(|_| anyhow::anyhow!("cairo surface is still borrowed"))?;

    let buffer = TextureBuffer::from_memory(
        renderer,
        &data,
        Fourcc::Argb8888,
        (width, height),
        false,
        Scale::from(scale),
        Transform::Normal,
        Vec::new(),
    )?;

    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> SsdTitlebar {
        SsdTitlebar::default()
    }

    #[test]
    fn buttons_are_right_aligned_in_configured_order() {
        let style = style();
        let bar = bar_rect(Size::from((400., 32.)), &style);
        let rects = button_rects(bar, &style);
        assert_eq!(
            rects.iter().map(|(b, _)| *b).collect::<Vec<_>>(),
            vec![
                SsdButton::Minimize,
                SsdButton::Maximize,
                SsdButton::Snap,
                SsdButton::Close
            ]
        );
        // Trailing edge inset by padding.
        let (_, close) = rects.last().unwrap();
        assert!((close.loc.x + close.size.w - (400. - style.padding)).abs() < 1e-9);
        // Neighbours separated by button_spacing.
        let (_, snap) = &rects[2];
        assert!((snap.loc.x + snap.size.w + style.button_spacing - close.loc.x).abs() < 1e-9);
    }

    #[test]
    fn hit_prefers_buttons_then_title() {
        let style = style();
        let size = Size::from((300., 32.));
        assert_eq!(
            hit(size, &style, Point::from((280., 16.))),
            Some(SsdHit::Button(SsdButton::Close))
        );
        assert_eq!(
            hit(size, &style, Point::from((10., 16.))),
            Some(SsdHit::Title)
        );
        assert_eq!(hit(size, &style, Point::from((10., 40.))), None);
    }

    #[test]
    fn inset_bar_matches_client_width() {
        let style = style();
        let bar = bar_rect_inset(Size::from((400., 32.)), &style, 2.);
        assert_eq!(bar.loc, Point::from((2., 2.)));
        assert_eq!(bar.size.w, 396.);
    }

    #[test]
    fn narrow_bar_drops_buttons_that_do_not_fit() {
        let style = style();
        let bar = bar_rect(Size::from((30., 32.)), &style);
        let rects = button_rects(bar, &style);
        assert!(rects.len() <= 1);
        for (_, rect) in rects {
            assert!(rect.loc.x >= bar.loc.x);
        }
    }

    #[test]
    fn colors_mix_between_endpoints() {
        let a = Color::new_unpremul(0., 0., 0., 1.);
        let b = Color::new_unpremul(1., 1., 1., 1.);
        let m = mix_color(a, b, 0.5);
        assert!((m.r - 0.5).abs() < 1e-6 && (m.a - 1.).abs() < 1e-6);
    }
}
