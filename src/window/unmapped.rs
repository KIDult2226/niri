use niri_config::PresetSize;
use smithay::desktop::Window;
use smithay::output::Output;
use smithay::utils::{Logical, Point};
use smithay::wayland::shell::xdg::ToplevelSurface;
use smithay::wayland::xdg_activation::XdgActivationTokenData;

use super::ResolvedWindowRules;

/// Launch hint from the shell: carries the icon origin/size and whether the
/// shell is driving its own pre-map placeholder overlay instead of compositor
/// OpenMorph.
#[derive(Debug, Clone, Copy)]
pub struct PlaceholderLaunch {
    /// Global logical point the launch came from.
    pub origin: Option<Point<f64, Logical>>,
    /// Logical size of the launch icon in pixels, if provided by the shell.
    pub icon_size: Option<f64>,
    /// True when the shell manages a pre-map placeholder card.
    pub shell_placeholder: bool,
}

#[derive(Debug)]
pub struct Unmapped {
    pub window: Window,
    pub state: InitialConfigureState,
    /// Activation token, if one was used on this unmapped window.
    pub activation_token_data: Option<XdgActivationTokenData>,
    /// A minimize request received before the first buffer was committed.
    pub wants_minimized: bool,
    /// Set when the launcher is showing a placeholder for this window.
    pub placeholder_launch: Option<PlaceholderLaunch>,
    /// Client PID whose launch environment this toplevel spent, if any.
    ///
    /// The launch environment of the app process is good for one window. If
    /// this toplevel is destroyed before its first buffer, the pid is released
    /// again so the app's real window can still use it.
    pub placeholder_pid: Option<u32>,
    /// The toplevel had no app_id when its initial configure was sent.
    ///
    /// Its launch hint claim is deferred to the first frame, when the app_id
    /// committed with it is known.
    pub launch_hint_deferred: bool,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum InitialConfigureState {
    /// The window has not been initially configured yet.
    NotConfigured {
        /// Whether the window requested to be fullscreened, and the requested output, if any.
        wants_fullscreen: Option<Option<Output>>,

        /// Whether the window requested to be maximized.
        wants_maximized: bool,
    },
    /// The window has been configured.
    Configured {
        /// Up-to-date rules.
        ///
        /// We start tracking window rules when sending the initial configure, since they don't
        /// affect anything before that.
        rules: ResolvedWindowRules,

        /// Resolved scrolling default width for this window.
        ///
        /// `None` means that the window will pick its own width.
        width: Option<PresetSize>,

        /// Resolved scrolling default height for this window.
        ///
        /// `None` means that the window will pick its own height.
        height: Option<PresetSize>,

        /// Resolved floating default width for this window.
        ///
        /// `None` means that the window will pick its own width.
        floating_width: Option<PresetSize>,

        /// Resolved floating default height for this window.
        ///
        /// `None` means that the window will pick its own height.
        floating_height: Option<PresetSize>,

        /// Whether the window should open full-width.
        is_full_width: bool,

        /// Output to open this window on.
        ///
        /// This can be `None` in cases like:
        ///
        /// - There are no outputs connected.
        /// - This is a dialog with a parent, and there was no explicit output set, so this dialog
        ///   should fetch the parent's current output again upon mapping.
        output: Option<Output>,

        /// Workspace to open this window on.
        workspace_name: Option<String>,

        /// Whether the window should be maximized to the screen edges.
        ///
        /// This corresponds to the window having the Maximized toplevel state, with the
        /// traditional maximize-to-edges layout.
        is_pending_maximized: bool,

        /// Whether the window should be maximized as a full-width tiled column.
        is_pending_column_maximized: bool,
    },
}

impl Unmapped {
    /// Wraps a newly created window that hasn't been initially configured yet.
    pub fn new(window: Window) -> Self {
        Self {
            window,
            state: InitialConfigureState::NotConfigured {
                wants_fullscreen: None,
                wants_maximized: false,
            },
            activation_token_data: None,
            wants_minimized: false,
            placeholder_launch: None,
            placeholder_pid: None,
            launch_hint_deferred: false,
        }
    }

    pub fn needs_initial_configure(&self) -> bool {
        matches!(self.state, InitialConfigureState::NotConfigured { .. })
    }

    pub fn toplevel(&self) -> &ToplevelSurface {
        self.window.toplevel().expect("no X11 support")
    }
}
