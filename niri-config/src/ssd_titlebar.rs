//! Style of the compositor-drawn titlebar that niri can add to windows whose `window-rule`
//! enables it.
//!
//! The titlebar is drawn above the client surface, and the client is configured with a
//! shorter height so nothing is covered. It is opt-in per window rule: apps with their own
//! CSD never get one unless a rule says so.

use knuffel::errors::DecodeError;
use knuffel::span::Spanned;
use knuffel::traits::ErrorSpan;

use crate::utils::MergeWith;
use crate::{Color, CornerRadius, FloatOrInt};

/// Which control to draw at the right end of the titlebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SsdButtonKind {
    /// Minimize the window (minimizes the whole column).
    Minimize,
    /// Toggle maximize-column.
    Maximize,
    /// Ask the shell to show a snap-zone picker below this button.
    Snap,
    /// Close the window.
    Close,
}

impl SsdButtonKind {
    pub const ALL: [Self; 4] = [Self::Minimize, Self::Maximize, Self::Snap, Self::Close];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimize => "minimize",
            Self::Maximize => "maximize",
            Self::Snap => "snap",
            Self::Close => "close",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }
}

/// Ordered list of titlebar buttons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsdButtons(pub Vec<SsdButtonKind>);

impl Default for SsdButtons {
    fn default() -> Self {
        Self(SsdButtonKind::ALL.to_vec())
    }
}

impl<S: ErrorSpan> knuffel::DecodeScalar<S> for SsdButtons {
    fn type_check(
        type_name: &Option<Spanned<knuffel::ast::TypeName, S>>,
        ctx: &mut knuffel::decode::Context<S>,
    ) {
        if let Some(type_name) = type_name {
            ctx.emit_error(DecodeError::unexpected(
                type_name,
                "type name",
                "no type name expected for this node",
            ));
        }
    }

    fn raw_decode(
        val: &Spanned<knuffel::ast::Literal, S>,
        ctx: &mut knuffel::decode::Context<S>,
    ) -> Result<Self, DecodeError<S>> {
        let knuffel::ast::Literal::String(value) = &**val else {
            ctx.emit_error(DecodeError::conversion(val, "expected a string"));
            return Ok(Self::default());
        };

        let mut buttons = Vec::new();
        for name in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match SsdButtonKind::parse(name) {
                Some(kind) => buttons.push(kind),
                None => ctx.emit_error(DecodeError::conversion(
                    val,
                    format!("unknown titlebar button {name:?}"),
                )),
            }
        }

        Ok(Self(buttons))
    }
}

/// Where the title text sits when it fits on one side.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, knuffel::DecodeScalar)]
#[knuffel(rename_all = "kebab-case")]
pub enum SsdTitleAlignment {
    /// Immediately after the leading padding.
    #[default]
    Left,
    /// Centered between the leading edge and the buttons.
    Center,
}

/// Resolved titlebar style.
#[derive(Debug, Clone, PartialEq)]
pub struct SsdTitlebar {
    /// Height of the titlebar and of the space reserved above the client surface.
    pub height: f64,
    /// Titlebar corner radius. `None` follows the window's `geometry-corner-radius`.
    pub corner_radius: Option<CornerRadius>,
    /// Background when the window is focused.
    pub active_background: Color,
    /// Background when the window is not focused.
    pub inactive_background: Color,
    /// Background when the window is urgent, regardless of focus.
    pub urgent_background: Color,
    /// Hairline around the titlebar, focused.
    pub active_border: Color,
    /// Hairline around the titlebar, unfocused.
    pub inactive_border: Color,
    /// Title color when focused.
    pub active_text: Color,
    /// Title color when unfocused.
    pub inactive_text: Color,
    /// Accent for the snap button and the focus glow.
    pub primary: Color,
    /// Background tint of the close button on hover/press.
    pub danger: Color,
    /// Glyph color when focused.
    pub active_icon: Color,
    /// Glyph color when unfocused.
    pub inactive_icon: Color,
    /// Button background on hover.
    pub hover: Color,
    /// Button background while pressed.
    pub pressed: Color,
    /// Transition duration for the focus/hover/press colors.
    pub animation_ms: u32,
    /// Buttons, left to right, at the right end of the titlebar.
    pub buttons: SsdButtons,
    /// Title alignment.
    pub title_alignment: SsdTitleAlignment,
    /// Pango font description for the title.
    pub font: String,
    /// Inset from the leading edge to the title, and from the buttons to the trailing edge.
    pub padding: f64,
    /// Gap between two adjacent buttons.
    pub button_spacing: f64,
    /// Width and height of one button's hit area.
    pub button_size: f64,
    /// Stroke width of the button glyphs.
    pub icon_width: f64,
}

impl Default for SsdTitlebar {
    fn default() -> Self {
        Self {
            height: 32.,
            corner_radius: None,
            active_background: Color::from_rgba8_unpremul(0x1b, 0x1b, 0x1f, 0xd1),
            inactive_background: Color::from_rgba8_unpremul(0x1b, 0x1b, 0x1f, 0x9e),
            urgent_background: Color::from_rgba8_unpremul(0x4a, 0x2a, 0x12, 0xd9),
            active_border: Color::from_rgba8_unpremul(0xff, 0xff, 0xff, 0x18),
            inactive_border: Color::from_rgba8_unpremul(0xff, 0xff, 0xff, 0x0d),
            active_text: Color::from_rgba8_unpremul(0xe6, 0xe1, 0xe5, 0xff),
            inactive_text: Color::from_rgba8_unpremul(0xb0, 0xab, 0xb2, 0xff),
            primary: Color::from_rgba8_unpremul(0xd0, 0xbc, 0xff, 0xff),
            danger: Color::from_rgba8_unpremul(0xff, 0xb4, 0xab, 0xff),
            active_icon: Color::from_rgba8_unpremul(0xe6, 0xe1, 0xe5, 0xff),
            inactive_icon: Color::from_rgba8_unpremul(0x8f, 0x8a, 0x93, 0xff),
            hover: Color::from_rgba8_unpremul(0xff, 0xff, 0xff, 0x1a),
            pressed: Color::from_rgba8_unpremul(0xff, 0xff, 0xff, 0x2e),
            animation_ms: 140,
            buttons: SsdButtons::default(),
            title_alignment: SsdTitleAlignment::Left,
            font: String::from("sans 10"),
            padding: 10.,
            button_spacing: 2.,
            button_size: 24.,
            icon_width: 1.5,
        }
    }
}

/// Partial titlebar style from configuration.
#[derive(Debug, Clone, Default, PartialEq, knuffel::Decode)]
pub struct SsdTitlebarPart {
    #[knuffel(child, unwrap(argument))]
    pub height: Option<FloatOrInt<8, 200>>,
    #[knuffel(child)]
    pub corner_radius: Option<CornerRadius>,
    #[knuffel(child)]
    pub active_background: Option<Color>,
    #[knuffel(child)]
    pub inactive_background: Option<Color>,
    #[knuffel(child)]
    pub urgent_background: Option<Color>,
    #[knuffel(child)]
    pub active_border: Option<Color>,
    #[knuffel(child)]
    pub inactive_border: Option<Color>,
    #[knuffel(child)]
    pub active_text: Option<Color>,
    #[knuffel(child)]
    pub inactive_text: Option<Color>,
    #[knuffel(child)]
    pub primary: Option<Color>,
    #[knuffel(child)]
    pub danger: Option<Color>,
    #[knuffel(child)]
    pub active_icon: Option<Color>,
    #[knuffel(child)]
    pub inactive_icon: Option<Color>,
    #[knuffel(child)]
    pub hover: Option<Color>,
    #[knuffel(child)]
    pub pressed: Option<Color>,
    #[knuffel(child, unwrap(argument))]
    pub animation_ms: Option<FloatOrInt<0, 2000>>,
    #[knuffel(child, unwrap(argument))]
    pub buttons: Option<SsdButtons>,
    #[knuffel(child, unwrap(argument))]
    pub title_alignment: Option<SsdTitleAlignment>,
    #[knuffel(child, unwrap(argument))]
    pub font: Option<String>,
    #[knuffel(child, unwrap(argument))]
    pub padding: Option<FloatOrInt<0, 200>>,
    #[knuffel(child, unwrap(argument))]
    pub button_spacing: Option<FloatOrInt<0, 100>>,
    #[knuffel(child, unwrap(argument))]
    pub button_size: Option<FloatOrInt<8, 120>>,
    #[knuffel(child, unwrap(argument))]
    pub icon_width: Option<FloatOrInt<0, 20>>,
}

macro_rules! merge_color {
    ($self:ident, $part:ident, $($field:ident),* $(,)?) => {
        $(
            if let Some(value) = $part.$field {
                $self.$field = value;
            }
        )*
    };
}

macro_rules! merge_number {
    ($self:ident, $part:ident, $($field:ident),* $(,)?) => {
        $(
            if let Some(value) = &$part.$field {
                $self.$field = value.0;
            }
        )*
    };
}

impl MergeWith<SsdTitlebarPart> for SsdTitlebar {
    fn merge_with(&mut self, part: &SsdTitlebarPart) {
        merge_number!(
            self,
            part,
            height,
            padding,
            button_spacing,
            button_size,
            icon_width,
        );
        merge_color!(
            self,
            part,
            active_background,
            inactive_background,
            urgent_background,
            active_border,
            inactive_border,
            active_text,
            inactive_text,
            primary,
            danger,
            active_icon,
            inactive_icon,
            hover,
            pressed,
        );

        if let Some(value) = &part.animation_ms {
            self.animation_ms = value.0 as u32;
        }
        if let Some(radius) = &part.corner_radius {
            self.corner_radius = Some(*radius);
        }
        if let Some(buttons) = &part.buttons {
            self.buttons = buttons.clone();
        }
        if let Some(alignment) = part.title_alignment {
            self.title_alignment = alignment;
        }
        if let Some(font) = &part.font {
            self.font = font.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_has_all_four_buttons_and_no_radius_override() {
        let style = SsdTitlebar::default();
        assert_eq!(style.height, 32.);
        assert_eq!(style.buttons.0, SsdButtonKind::ALL.to_vec());
        assert!(style.corner_radius.is_none());
        assert_eq!(style.title_alignment, SsdTitleAlignment::Left);
    }

    #[test]
    fn button_names_round_trip() {
        for kind in SsdButtonKind::ALL {
            assert_eq!(SsdButtonKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(SsdButtonKind::parse("bogus"), None);
    }
}
