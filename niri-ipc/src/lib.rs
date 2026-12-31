//! Types for communicating with niri via IPC.
//!
//! After connecting to the niri socket, you can send [`Request`]s. Niri will process them one by
//! one, in order, and to each request it will respond with a single [`Reply`], which is a `Result`
//! wrapping a [`Response`].
//!
//! If you send a [`Request::EventStream`], niri will *stop* reading subsequent [`Request`]s, and
//! will start continuously writing compositor [`Event`]s to the socket. If you'd like to read an
//! event stream and write more requests at the same time, you need to use two IPC sockets.
//!
//! <div class="warning">
//!
//! Requests are *always* processed separately. Time passes between requests, even when sending
//! multiple requests to the socket at once. For example, sending [`Request::Workspaces`] and
//! [`Request::Windows`] together may not return consistent results (e.g. a window may open on a
//! new workspace in-between the two responses). This goes for actions too: sending
//! [`Action::FocusWindow`] and <code>[Action::CloseWindow] { id: None }</code> together may close
//! the wrong window because a different window got focused in-between these requests.
//!
//! </div>
//!
//! You can use the [`socket::Socket`] helper if you're fine with blocking communication. However,
//! it is a fairly simple helper, so if you need async, or if you're using a different language,
//! you are encouraged to communicate with the socket manually.
//!
//! 1. Read the socket filesystem path from [`socket::SOCKET_PATH_ENV`] (`$NIRI_SOCKET`).
//! 2. Connect to the socket and write a JSON-formatted [`Request`] on a single line. You can follow
//!    up with a line break and a flush, or just flush and shutdown the write end of the socket.
//! 3. Niri will respond with a single line JSON-formatted [`Reply`].
//! 4. You can keep writing [`Request`]s, each on a single line, and read [`Reply`]s, also each on a
//!    separate line.
//! 5. After you request an event stream, niri will keep responding with JSON-formatted [`Event`]s,
//!    on a single line each.
//!
//! ## Backwards compatibility
//!
//! This crate follows the niri version. It is **not** API-stable in terms of the Rust semver. In
//! particular, expect new struct fields and enum variants to be added in patch version bumps.
//!
//! Use an exact version requirement to avoid breaking changes:
//!
//! ```toml
//! [dependencies]
//! niri-ipc = "=26.12.0"
//! ```
//!
//! ## Features
//!
//! This crate defines the following features:
//! - `json-schema`: derives the [schemars](https://lib.rs/crates/schemars) `JsonSchema` trait for
//!   the types.
//! - `clap`: derives the clap CLI parsing traits for some types. Used internally by niri itself.
#![warn(missing_docs)]

use std::collections::HashMap;
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub mod socket;
pub mod state;

/// Request from client to niri.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum Request {
    /// Request the version string for the running niri instance.
    Version,
    /// Request supported fork extensions without changing compositor state.
    Capabilities,
    /// Replace this connection's window animation targets. An empty list clears them.
    /// Targets expire when this IPC connection closes; coordinates are output-local logical units.
    SetWindowAnimationTargets {
        /// Complete replacement for the hints owned by this connection (at most 1024).
        targets: Vec<WindowAnimationTarget>,
    },
    /// Request information about connected outputs.
    Outputs,
    /// Request information about workspaces.
    Workspaces,
    /// Request information about open windows.
    Windows,
    /// Request information about layer-shell surfaces.
    Layers,
    /// Request information about the configured keyboard layouts.
    KeyboardLayouts,
    /// Request information about the focused output.
    FocusedOutput,
    /// Request information about the focused window.
    FocusedWindow,
    /// Request picking a window and get its information.
    PickWindow,
    /// Request picking a color from the screen.
    PickColor,
    /// Perform an action.
    Action(Action),
    /// Change output configuration temporarily.
    ///
    /// The configuration is changed temporarily and not saved into the config file. If the output
    /// configuration subsequently changes in the config file, these temporary changes will be
    /// forgotten.
    Output {
        /// Output name.
        output: String,
        /// Configuration to apply.
        action: OutputAction,
    },
    /// Start continuously receiving events from the compositor.
    ///
    /// The compositor should reply with `Reply::Ok(Response::Handled)`, then continuously send
    /// [`Event`]s, one per line.
    ///
    /// The event stream will always give you the full current state up-front. For example, the
    /// first workspace-related event you will receive will be [`Event::WorkspacesChanged`]
    /// containing the full current workspaces state. You *do not* need to separately send
    /// [`Request::Workspaces`] when using the event stream.
    ///
    /// Where reasonable, event stream state updates are atomic, though this is not always the
    /// case. For example, a window may end up with a workspace id for a workspace that had already
    /// been removed. This can happen if the corresponding [`Event::WorkspacesChanged`] arrives
    /// before the corresponding [`Event::WindowOpenedOrChanged`].
    EventStream,
    /// Respond with an error (for testing error handling).
    ReturnError,
    /// Request information about the overview.
    OverviewState,
    /// Request information about screencasts.
    Casts,
    /// Replace this connection's dock hot zones. Zones expire when this IPC connection
    /// closes. Coordinates are output-local logical units, measured after the output
    /// transform, and name the range of the named edge where the shell owns the touch.
    SetDockEdgeZones {
        /// Complete replacement for the zones owned by this connection (at most 256).
        zones: Vec<DockEdgeZone>,
    },
    /// Apply a temporary upward visual translation to one window.
    ///
    /// The lift is absolute (never accumulated), visual-only, and bounded by the
    /// target output's logical height. It is owned by this IPC connection and clears
    /// on connection close, focus/workspace/output/layout changes, or interactive
    /// move/resize. `lift = 0` clears only `id` (stale ids are a safe no-op).
    SetWindowLift {
        /// Live compositor window ID.
        id: u64,
        /// Logical pixels to move the window visually upward; 0 restores it.
        lift: f64,
    },
    /// Mark one layer-shell namespace of this same process as a trusted local input
    /// surface (for example the on-screen keyboard overlay). Trust is bound to the
    /// caller's process (peer credentials matched against the Wayland client), the
    /// exact namespace, and this IPC connection; only non-focusable overlay/top layer
    /// surfaces on an unlocked desktop qualify. `namespace = None` clears it.
    SetTrustedInputLayer {
        /// Exact layer-shell namespace to trust; `None` clears this connection's entry.
        namespace: Option<String>,
    },
    /// Subscribe this dedicated IPC connection to validated text-input-v3 caret geometry
    /// and confirmed editor-tap points for the focused window.
    ///
    /// Requires the same process to have a live trusted input layer registered for
    /// `namespace`. The reply is [`Response::Handled`] followed by newline-delimited
    /// [`TextInputGeometryEvent`] values; closing the connection ends the subscription.
    /// No text content, keys, or general event-stream events are sent.
    SubscribeTextInputGeometry {
        /// Exact trusted layer-shell namespace of the caller's input surface.
        namespace: String,
    },
}

/// Reply from niri to client.
///
/// Every request gets one reply.
///
/// * If an error had occurred, it will be an `Reply::Err`.
/// * If the request does not need any particular response, it will be
///   `Reply::Ok(Response::Handled)`. Kind of like an `Ok(())`.
/// * Otherwise, it will be `Reply::Ok(response)` with one of the other [`Response`] variants.
pub type Reply = Result<Response, String>;

/// Successful response from niri to client.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum Response {
    /// A request that does not need a response was handled successfully.
    Handled,
    /// The version string for the running niri instance.
    Version(String),
    /// Supported fork extensions.
    Capabilities(Capabilities),
    /// Information about connected outputs.
    ///
    /// Map from output name to output info.
    Outputs(HashMap<String, Output>),
    /// Information about workspaces.
    Workspaces(Vec<Workspace>),
    /// Information about open windows.
    Windows(Vec<Window>),
    /// Information about layer-shell surfaces.
    Layers(Vec<LayerSurface>),
    /// Information about the keyboard layout.
    KeyboardLayouts(KeyboardLayouts),
    /// Information about the focused output.
    FocusedOutput(Option<Output>),
    /// Information about the focused window.
    FocusedWindow(Option<Window>),
    /// Information about the picked window.
    PickedWindow(Option<Window>),
    /// Information about the picked color.
    PickedColor(Option<PickedColor>),
    /// Output configuration change result.
    OutputConfigChanged(OutputConfigChanged),
    /// Information about the overview.
    OverviewState(Overview),
    /// Information about screencasts.
    Casts(Vec<Cast>),
    /// Applied temporary window lift after `SetWindowLift`.
    WindowLift {
        /// Live compositor window ID.
        id: u64,
        /// Applied upward translation in logical pixels (0 when cleared or absent).
        lift: f64,
    },
}

/// Extensions supported by this niri fork.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct Capabilities {
    /// Native window minimization, restoration, and [`Window::is_minimized`].
    pub window_minimization: bool,
    /// Shared minimize/restore scale animation and connection-owned target hints.
    #[serde(default)]
    pub window_minimization_animation: bool,
    /// Supported values for `animations { window-minimize-effect "..."; }`.
    #[serde(default)]
    pub window_minimization_effects: Vec<String>,
    /// [`Request::SetWindowLift`] and [`WindowLayout::lift_y`] are supported.
    #[serde(default)]
    pub window_lift: bool,
    /// [`Request::SetTrustedInputLayer`] input-surface popup-grab handling is supported.
    #[serde(default)]
    pub trusted_input_layer: bool,
    /// [`Request::SubscribeTextInputGeometry`] and trusted caret geometry events are supported.
    #[serde(default)]
    pub text_input_geometry: bool,
    /// Per-output `color-lut` config and [`OutputAction::ColorLut`] are supported.
    #[serde(default)]
    pub color_lut: bool,
}

/// Events on a trusted [`Request::SubscribeTextInputGeometry`] connection.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum TextInputGeometryEvent {
    /// Validated text-input-v3 cursor rectangle in focused window content-local logical
    /// coordinates, or a clear/unknown event when both fields are `null`.
    ///
    /// The rectangle is `[x, y, width, height]`, normalized out of window-geometry and
    /// subsurface offsets, and excludes any temporary visual window lift. A zero-width,
    /// positive-height rectangle is a valid caret. `window_id` is `Some` only when the
    /// geometry belongs to the currently focused active text-input window.
    TextInputGeometry {
        /// Live compositor window ID, or `None` when clearing/unknown.
        window_id: Option<u64>,
        /// Content-local `[x, y, width, height]`, or `None` when clearing/unknown.
        rect: Option<[i32; 4]>,
    },
    /// A confirmed short tap or left click on the surface tree holding text-input edit
    /// focus, in focused window content-local logical coordinates.
    ///
    /// Emitted only while no cursor geometry is available; any geometry event or clear
    /// replaces it.
    TextInputTap {
        /// Live compositor window ID.
        window_id: u64,
        /// Content-local `[x, y]` point.
        point: [i32; 2],
    },
}

/// Dock edge in the output's logical coordinate system, after output transform.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum DockEdge {
    /// Left edge.
    Left,
    /// Right edge.
    Right,
    /// Top edge.
    Top,
    /// Bottom edge.
    Bottom,
}

/// A shell-owned hot zone on one output edge: touches starting here belong to the
/// shell (for example the hidden dock's peek strip), so the compositor must not treat
/// them as edge-swipe gestures.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct DockEdgeZone {
    /// Output connector name.
    pub output: String,
    /// Which edge the zone sits on.
    pub edge: DockEdge,
    /// Zone start along the edge, in output-local logical units after the transform.
    pub start: f64,
    /// Zone end along the edge, in output-local logical units after the transform.
    pub end: f64,
    /// Optional vertical extent upward from the edge, in output-local logical units
    /// after the transform. Shells use this to keep a thick collapsed pill fully
    /// touchable even when the configured edge-zone width is smaller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,
}

/// A window's visual representation on one output. Never matched by title or app ID.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct WindowAnimationTarget {
    /// Live compositor window ID.
    pub id: u64,
    /// Output connector name.
    pub output: String,
    /// Logical rectangle: x, y, width, height. All values must be finite; sizes must be positive.
    pub rect: [f64; 4],
    /// Optional uniquely named layer surface on this output. If present, the rectangle is
    /// surface-local and niri converts it using the compositor's actual layer placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer_namespace: Option<String>,
    /// Dock edge, used for directional fallbacks.
    pub edge: DockEdge,
}

/// Overview information.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct Overview {
    /// Whether the overview is currently open.
    pub is_open: bool,
}

/// Color picked from the screen.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct PickedColor {
    /// Color values as red, green, blue, each ranging from 0.0 to 1.0.
    pub rgb: [f64; 3],
}

/// Actions that niri can perform.
// Variants in this enum should match the spelling of the ones in niri-config. Most, but not all,
// variants from niri-config should be present here.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "clap", derive(clap::Parser))]
#[cfg_attr(feature = "clap", command(subcommand_value_name = "ACTION"))]
#[cfg_attr(feature = "clap", command(subcommand_help_heading = "Actions"))]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum Action {
    /// Exit niri.
    Quit {
        /// Skip the "Press Enter to confirm" prompt.
        #[serde(default)]
        #[cfg_attr(feature = "clap", arg(short, long))]
        skip_confirmation: bool,
    },
    /// Change the virtual terminal.
    ChangeVt {
        /// Virtual terminal to change to.
        #[cfg_attr(feature = "clap", arg(required = true))]
        vt: u8,
    },
    /// Power off all monitors via DPMS.
    PowerOffMonitors {},
    /// Power on all monitors via DPMS.
    PowerOnMonitors {},
    /// Spawn a command.
    Spawn {
        /// Command to spawn.
        #[cfg_attr(feature = "clap", arg(last = true, required = true))]
        command: Vec<String>,
    },
    /// Spawn a command through the shell.
    SpawnSh {
        /// Command to run.
        #[cfg_attr(feature = "clap", arg(last = true, required = true))]
        command: String,
    },
    /// Do a screen transition.
    DoScreenTransition {
        /// Delay in milliseconds for the screen to freeze before starting the transition.
        #[cfg_attr(feature = "clap", arg(short, long))]
        delay_ms: Option<u16>,
    },
    /// Open the screenshot UI.
    Screenshot {
        /// Whether to show the mouse pointer by default in the screenshot UI.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(short = 'p', long, action = clap::ArgAction::Set, default_value_t = true))]
        show_pointer: bool,

        /// Whether to send a notification after capturing the screenshot.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(short = 'n', long, action = clap::ArgAction::Set, default_value_t = true))]
        send_notification: bool,

        /// Path to save the screenshot to.
        ///
        /// The path must be absolute, otherwise an error is returned.
        ///
        /// If `None`, the screenshot is saved according to the `screenshot-path` config setting.
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set))]
        path: Option<String>,
    },
    /// Screenshot the focused screen.
    ScreenshotScreen {
        /// Write the screenshot to disk in addition to putting it in your clipboard.
        ///
        /// The screenshot is saved according to the `screenshot-path` config setting.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(short = 'd', long, action = clap::ArgAction::Set, default_value_t = true))]
        write_to_disk: bool,

        /// Whether to include the mouse pointer in the screenshot.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(short = 'p', long, action = clap::ArgAction::Set, default_value_t = true))]
        show_pointer: bool,

        /// Whether to send a notification after capturing the screenshot.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(short = 'n', long, action = clap::ArgAction::Set, default_value_t = true))]
        send_notification: bool,

        /// Path to save the screenshot to.
        ///
        /// The path must be absolute, otherwise an error is returned.
        ///
        /// If `None`, the screenshot is saved according to the `screenshot-path` config setting.
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set))]
        path: Option<String>,
    },
    /// Screenshot a window.
    #[cfg_attr(feature = "clap", clap(about = "Screenshot the focused window"))]
    ScreenshotWindow {
        /// Id of the window to screenshot.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
        /// Write the screenshot to disk in addition to putting it in your clipboard.
        ///
        /// The screenshot is saved according to the `screenshot-path` config setting.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(short = 'd', long, action = clap::ArgAction::Set, default_value_t = true))]
        write_to_disk: bool,

        /// Whether to include the mouse pointer in the screenshot.
        ///
        /// The pointer will be included only if the window is currently receiving pointer input
        /// (usually this means the pointer is on top of the window).
        #[serde(default)]
        #[cfg_attr(feature = "clap", arg(short = 'p', long, action = clap::ArgAction::Set, default_value_t = false))]
        show_pointer: bool,

        /// Whether to send a notification after capturing the screenshot.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(short = 'n', long, action = clap::ArgAction::Set, default_value_t = true))]
        send_notification: bool,

        /// Path to save the screenshot to.
        ///
        /// The path must be absolute, otherwise an error is returned.
        ///
        /// If `None`, the screenshot is saved according to the `screenshot-path` config setting.
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set))]
        path: Option<String>,
    },
    /// Enable or disable the keyboard shortcuts inhibitor (if any) for the focused surface.
    ToggleKeyboardShortcutsInhibit {},
    /// Close a window.
    #[cfg_attr(feature = "clap", clap(about = "Close the focused window"))]
    CloseWindow {
        /// Id of the window to close.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Minimize a window without closing it.
    MinimizeWindow {
        /// Id of the window to minimize; omit to use the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Restore and focus a minimized window in the current workspace.
    RestoreWindow {
        /// Id of the window to restore; omit to restore the most recently minimized window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
        /// Restore to this output's current workspace instead of the active output.
        #[cfg_attr(feature = "clap", arg(long))]
        output: Option<String>,
    },
    /// Toggle fullscreen on a window.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Toggle fullscreen on the focused window")
    )]
    FullscreenWindow {
        /// Id of the window to toggle fullscreen of.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Toggle windowed (fake) fullscreen on a window.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Toggle windowed (fake) fullscreen on the focused window")
    )]
    ToggleWindowedFullscreen {
        /// Id of the window to toggle windowed fullscreen of.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Make a window fullscreen.
    #[cfg_attr(feature = "clap", clap(about = "Make the focused window fullscreen"))]
    SetWindowFullscreen {
        /// Id of the window to make fullscreen.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Take a window out of fullscreen.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Take the focused window out of fullscreen")
    )]
    UnsetWindowFullscreen {
        /// Id of the window to take out of fullscreen.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Maximize a window to the screen edges.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Maximize the focused window to the screen edges")
    )]
    SetWindowMaximizedToEdges {
        /// Id of the window to maximize to edges.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Unmaximize a window from the screen edges.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Unmaximize the focused window from the screen edges")
    )]
    UnsetWindowMaximizedToEdges {
        /// Id of the window to unmaximize from edges.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Enable windowed (fake) fullscreen on a window.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Enable windowed (fake) fullscreen on the focused window")
    )]
    SetWindowedFullscreen {
        /// Id of the window to enable windowed fullscreen on.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Disable windowed (fake) fullscreen on a window.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Disable windowed (fake) fullscreen on the focused window")
    )]
    UnsetWindowedFullscreen {
        /// Id of the window to disable windowed fullscreen on.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Focus a window by id.
    FocusWindow {
        /// Id of the window to focus.
        #[cfg_attr(feature = "clap", arg(long))]
        id: u64,
    },
    /// Focus a window in the focused column by index.
    FocusWindowInColumn {
        /// Index of the window in the column.
        ///
        /// The index starts from 1 for the topmost window.
        #[cfg_attr(feature = "clap", arg())]
        index: u8,
    },
    /// Focus the previously focused window.
    FocusWindowPrevious {
        /// Which windows to consider. Defaults to all windows.
        #[cfg_attr(feature = "clap", arg(long))]
        #[serde(default)]
        scope: Option<RecentWindowsScope>,
        /// Additional filter for the considered windows.
        #[cfg_attr(feature = "clap", arg(long))]
        #[serde(default)]
        filter: Option<RecentWindowsFilter>,
    },
    /// Focus the next layer-shell panel with on-demand focus.
    FocusPanelNext {},
    /// Focus the previous layer-shell panel with on-demand focus.
    FocusPanelPrevious {},
    /// Focus the column to the left.
    FocusColumnLeft {},
    /// Focus the column to the right.
    FocusColumnRight {},
    /// Scroll the view to the next column on the left without changing focus.
    ScrollColumnLeft {},
    /// Scroll the view to the next column on the right without changing focus.
    ScrollColumnRight {},
    /// Focus the first column.
    FocusColumnFirst {},
    /// Focus the last column.
    FocusColumnLast {},
    /// Focus the next column to the right, looping if at end.
    FocusColumnRightOrFirst {},
    /// Focus the next column to the left, looping if at start.
    FocusColumnLeftOrLast {},
    /// Focus a column by index.
    FocusColumn {
        /// Index of the column to focus.
        ///
        /// The index starts from 1 for the first column.
        #[cfg_attr(feature = "clap", arg())]
        index: usize,
    },
    /// Focus the window or the monitor above.
    FocusWindowOrMonitorUp {},
    /// Focus the window or the monitor below.
    FocusWindowOrMonitorDown {},
    /// Focus the column or the monitor to the left.
    FocusColumnOrMonitorLeft {},
    /// Focus the column or the monitor to the right.
    FocusColumnOrMonitorRight {},
    /// Focus the window below.
    FocusWindowDown {},
    /// Focus the window above.
    FocusWindowUp {},
    /// Focus the window below or the column to the left.
    FocusWindowDownOrColumnLeft {},
    /// Focus the window below or the column to the right.
    FocusWindowDownOrColumnRight {},
    /// Focus the window above or the column to the left.
    FocusWindowUpOrColumnLeft {},
    /// Focus the window above or the column to the right.
    FocusWindowUpOrColumnRight {},
    /// Focus the window or the workspace below.
    FocusWindowOrWorkspaceDown {},
    /// Focus the window or the workspace above.
    FocusWindowOrWorkspaceUp {},
    /// Focus the topmost window.
    FocusWindowTop {},
    /// Focus the bottommost window.
    FocusWindowBottom {},
    /// Focus the window below or the topmost window.
    FocusWindowDownOrTop {},
    /// Focus the window above or the bottommost window.
    FocusWindowUpOrBottom {},
    /// Move the focused column to the left.
    MoveColumnLeft {
        /// Whether the focus should follow the moved column.
        ///
        /// If `true` (the default), the focus will follow the column to the left.
        /// If `false`, the focus will remain on the original column index.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused column to the right.
    MoveColumnRight {
        /// Whether the focus should follow the moved column.
        ///
        /// If `true` (the default), the focus will follow the column to the right.
        /// If `false`, the focus will remain on the original column index.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused column to the start of the workspace.
    MoveColumnToFirst {
        /// Whether the focus should follow the moved column.
        ///
        /// If `true` (the default), the focus will follow the column to the beginning of the
        /// workspace.
        /// If `false`, the focus will remain on the original column index.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused column to the end of the workspace.
    MoveColumnToLast {
        /// Whether the focus should follow the moved column.
        ///
        /// If `true` (the default), the focus will follow the column to the end of the workspace.
        /// If `false`, the focus will remain on the original column index.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused column to the left or to the monitor to the left.
    MoveColumnLeftOrToMonitorLeft {},
    /// Move the focused column to the right or to the monitor to the right.
    MoveColumnRightOrToMonitorRight {},
    /// Move the focused column to a specific index on its workspace.
    MoveColumnToIndex {
        /// New index for the column.
        ///
        /// The index starts from 1 for the first column.
        #[cfg_attr(feature = "clap", arg())]
        index: usize,
        /// Whether the focus should follow the moved column.
        ///
        /// If `true` (the default), the focus will follow the column to its new index.
        /// If `false`, the focus will remain on the original column index.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused window down in a column.
    MoveWindowDown {
        /// Whether the focus should follow the moved window.
        ///
        /// If `true` (the default), the focus will follow the window down.
        /// If `false`, the focus will remain on the original tile index.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused window up in a column.
    MoveWindowUp {
        /// Whether the focus should follow the moved window.
        ///
        /// If `true` (the default), the focus will follow the window up.
        /// If `false`, the focus will remain on the original tile index.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused window down in a column or to the workspace below.
    MoveWindowDownOrToWorkspaceDown {},
    /// Move the focused window up in a column or to the workspace above.
    MoveWindowUpOrToWorkspaceUp {},
    /// Consume or expel a window left.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Consume or expel the focused window left")
    )]
    ConsumeOrExpelWindowLeft {
        /// Id of the window to consume or expel.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Consume or expel a window right.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Consume or expel the focused window right")
    )]
    ConsumeOrExpelWindowRight {
        /// Id of the window to consume or expel.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Consume the window to the right into the focused column.
    ConsumeWindowIntoColumn {},
    /// Expel the bottom window from the focused column.
    ExpelWindowFromColumn {},
    /// Swap focused window with one to the right.
    SwapWindowRight {
        /// Whether the focus should follow the currently focused window.
        ///
        /// If `true` (the default), the focus will follow the window to the right.
        /// If `false`, the focus will switch to the window coming from the right.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Swap focused window with one to the left.
    SwapWindowLeft {
        /// Whether the focus should follow the currently focused window.
        ///
        /// If `true` (the default), the focus will follow the window to the left.
        /// If `false`, the focus will switch to the window coming from the left.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Toggle the focused column between normal and tabbed display.
    ToggleColumnTabbedDisplay {},
    /// Set the display mode of the focused column.
    SetColumnDisplay {
        /// Display mode to set.
        #[cfg_attr(feature = "clap", arg())]
        display: ColumnDisplay,
    },
    /// Center the focused column on the screen.
    CenterColumn {},
    /// Center a window on the screen.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Center the focused window on the screen")
    )]
    CenterWindow {
        /// Id of the window to center.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Center all fully visible columns on the screen.
    CenterVisibleColumns {},
    /// Focus the workspace below.
    FocusWorkspaceDown {
        /// Switch to the workspace instantly, without the workspace switch animation.
        #[cfg_attr(feature = "clap", arg(long))]
        #[serde(default)]
        skip_animation: bool,
    },
    /// Focus the workspace above.
    FocusWorkspaceUp {
        /// Switch to the workspace instantly, without the workspace switch animation.
        #[cfg_attr(feature = "clap", arg(long))]
        #[serde(default)]
        skip_animation: bool,
    },
    /// Focus a workspace by reference (index or name).
    FocusWorkspace {
        /// Reference (index or name) of the workspace to focus.
        #[cfg_attr(feature = "clap", arg())]
        reference: WorkspaceReferenceArg,

        /// Switch to the workspace instantly, without the workspace switch animation.
        #[cfg_attr(feature = "clap", arg(long))]
        #[serde(default)]
        skip_animation: bool,
    },
    /// Focus the previous workspace.
    FocusWorkspacePrevious {
        /// Switch to the workspace instantly, without the workspace switch animation.
        #[cfg_attr(feature = "clap", arg(long))]
        #[serde(default)]
        skip_animation: bool,
    },
    /// Move the focused window to the workspace below.
    MoveWindowToWorkspaceDown {
        /// Whether the focus should follow the target workspace.
        ///
        /// If `true` (the default), the focus will follow the window to the new workspace. If
        /// `false`, the focus will remain on the original workspace.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused window to the workspace above.
    MoveWindowToWorkspaceUp {
        /// Whether the focus should follow the target workspace.
        ///
        /// If `true` (the default), the focus will follow the window to the new workspace. If
        /// `false`, the focus will remain on the original workspace.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move a window to a workspace.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Move the focused window to a workspace by reference (index or name)")
    )]
    MoveWindowToWorkspace {
        /// Id of the window to move.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        window_id: Option<u64>,

        /// Reference (index or name) of the workspace to move the window to.
        #[cfg_attr(feature = "clap", arg())]
        reference: WorkspaceReferenceArg,

        /// Whether the focus should follow the moved window.
        ///
        /// If `true` (the default) and the window to move is focused, the focus will follow the
        /// window to the new workspace. If `false`, the focus will remain on the original
        /// workspace.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused window to a new workspace below a workspace.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Move the focused window to a new workspace below the focused workspace")
    )]
    MoveWindowToNewWorkspaceBelow {
        /// Reference (index or name) of the workspace below which to put the new window.
        ///
        /// If `None`, uses the focused workspace.
        #[cfg_attr(feature = "clap", arg())]
        reference: Option<WorkspaceReferenceArg>,

        /// Whether the focus should follow the moved window.
        ///
        /// If `true` (the default), the focus will follow the window to the new workspace. If
        /// `false`, the focus will remain on the original workspace.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused window to a new workspace above a workspace.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Move the focused window to a new workspace above the focused workspace")
    )]
    MoveWindowToNewWorkspaceAbove {
        /// Reference (index or name) of the workspace above which to put the new window.
        ///
        /// If `None`, uses the focused workspace.
        #[cfg_attr(feature = "clap", arg())]
        reference: Option<WorkspaceReferenceArg>,

        /// Whether the focus should follow the moved window.
        ///
        /// If `true` (the default), the focus will follow the window to the new workspace. If
        /// `false`, the focus will remain on the original workspace.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused column to a new workspace below a workspace.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Move the focused column to a new workspace below the focused workspace")
    )]
    MoveColumnToNewWorkspaceBelow {
        /// Reference (index or name) of the workspace below which to put the new column.
        ///
        /// If `None`, uses the focused workspace.
        #[cfg_attr(feature = "clap", arg())]
        reference: Option<WorkspaceReferenceArg>,

        /// Whether the focus should follow the moved column.
        ///
        /// If `true` (the default), the focus will follow the column to the new workspace. If
        /// `false`, the focus will remain on the original workspace.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused column to a new workspace above a workspace.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Move the focused column to a new workspace above the focused workspace")
    )]
    MoveColumnToNewWorkspaceAbove {
        /// Reference (index or name) of the workspace above which to put the new column.
        ///
        /// If `None`, uses the focused workspace.
        #[cfg_attr(feature = "clap", arg())]
        reference: Option<WorkspaceReferenceArg>,

        /// Whether the focus should follow the moved column.
        ///
        /// If `true` (the default), the focus will follow the column to the new workspace. If
        /// `false`, the focus will remain on the original workspace.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused column to the workspace below.
    MoveColumnToWorkspaceDown {
        /// Whether the focus should follow the target workspace.
        ///
        /// If `true` (the default), the focus will follow the column to the new workspace. If
        /// `false`, the focus will remain on the original workspace.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused column to the workspace above.
    MoveColumnToWorkspaceUp {
        /// Whether the focus should follow the target workspace.
        ///
        /// If `true` (the default), the focus will follow the column to the new workspace. If
        /// `false`, the focus will remain on the original workspace.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused column to a workspace by reference (index or name).
    MoveColumnToWorkspace {
        /// Reference (index or name) of the workspace to move the column to.
        #[cfg_attr(feature = "clap", arg())]
        reference: WorkspaceReferenceArg,

        /// Whether the focus should follow the target workspace.
        ///
        /// If `true` (the default), the focus will follow the column to the new workspace. If
        /// `false`, the focus will remain on the original workspace.
        #[serde(default = "default_true")]
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set, default_value_t = true))]
        focus: bool,
    },
    /// Move the focused workspace down.
    MoveWorkspaceDown {},
    /// Move the focused workspace up.
    MoveWorkspaceUp {},
    /// Move a workspace to a specific index on its monitor.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Move the focused workspace to a specific index on its monitor")
    )]
    MoveWorkspaceToIndex {
        /// New index for the workspace.
        #[cfg_attr(feature = "clap", arg())]
        index: usize,

        /// Reference (index or name) of the workspace to move.
        ///
        /// If `None`, uses the focused workspace.
        #[cfg_attr(feature = "clap", arg(long))]
        reference: Option<WorkspaceReferenceArg>,
    },
    /// Set the name of a workspace.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Set the name of the focused workspace")
    )]
    SetWorkspaceName {
        /// New name for the workspace.
        #[cfg_attr(feature = "clap", arg())]
        name: String,

        /// Reference (index or name) of the workspace to name.
        ///
        /// If `None`, uses the focused workspace.
        #[cfg_attr(feature = "clap", arg(long))]
        workspace: Option<WorkspaceReferenceArg>,
    },
    /// Unset the name of a workspace.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Unset the name of the focused workspace")
    )]
    UnsetWorkspaceName {
        /// Reference (index or name) of the workspace to unname.
        ///
        /// If `None`, uses the focused workspace.
        #[cfg_attr(feature = "clap", arg())]
        reference: Option<WorkspaceReferenceArg>,
    },
    /// Focus the monitor to the left.
    FocusMonitorLeft {},
    /// Focus the monitor to the right.
    FocusMonitorRight {},
    /// Focus the monitor below.
    FocusMonitorDown {},
    /// Focus the monitor above.
    FocusMonitorUp {},
    /// Focus the previous monitor.
    FocusMonitorPrevious {},
    /// Focus the next monitor.
    FocusMonitorNext {},
    /// Focus a monitor by name.
    FocusMonitor {
        /// Name of the output to focus.
        #[cfg_attr(feature = "clap", arg())]
        output: String,
    },
    /// Move the focused window to the monitor to the left.
    MoveWindowToMonitorLeft {},
    /// Move the focused window to the monitor to the right.
    MoveWindowToMonitorRight {},
    /// Move the focused window to the monitor below.
    MoveWindowToMonitorDown {},
    /// Move the focused window to the monitor above.
    MoveWindowToMonitorUp {},
    /// Move the focused window to the previous monitor.
    MoveWindowToMonitorPrevious {},
    /// Move the focused window to the next monitor.
    MoveWindowToMonitorNext {},
    /// Move a window to a specific monitor.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Move the focused window to a specific monitor")
    )]
    MoveWindowToMonitor {
        /// Id of the window to move.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,

        /// The target output name.
        #[cfg_attr(feature = "clap", arg())]
        output: String,
    },
    /// Move the focused column to the monitor to the left.
    MoveColumnToMonitorLeft {},
    /// Move the focused column to the monitor to the right.
    MoveColumnToMonitorRight {},
    /// Move the focused column to the monitor below.
    MoveColumnToMonitorDown {},
    /// Move the focused column to the monitor above.
    MoveColumnToMonitorUp {},
    /// Move the focused column to the previous monitor.
    MoveColumnToMonitorPrevious {},
    /// Move the focused column to the next monitor.
    MoveColumnToMonitorNext {},
    /// Move the focused column to a specific monitor.
    MoveColumnToMonitor {
        /// The target output name.
        #[cfg_attr(feature = "clap", arg())]
        output: String,
    },
    /// Change the width of a window.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Change the width of the focused window")
    )]
    SetWindowWidth {
        /// Id of the window whose width to set.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,

        /// How to change the width.
        #[cfg_attr(feature = "clap", arg(allow_hyphen_values = true))]
        change: SizeChange,
    },
    /// Change the height of a window.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Change the height of the focused window")
    )]
    SetWindowHeight {
        /// Id of the window whose height to set.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,

        /// How to change the height.
        #[cfg_attr(feature = "clap", arg(allow_hyphen_values = true))]
        change: SizeChange,
    },
    /// Reset the height of a window back to automatic.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Reset the height of the focused window back to automatic")
    )]
    ResetWindowHeight {
        /// Id of the window whose height to reset.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Switch between preset column widths.
    SwitchPresetColumnWidth {},
    /// Switch between preset column widths backwards.
    SwitchPresetColumnWidthBack {},
    /// Switch between preset window widths.
    SwitchPresetWindowWidth {
        /// Id of the window whose width to switch.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Switch between preset window widths backwards.
    SwitchPresetWindowWidthBack {
        /// Id of the window whose width to switch.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Switch between preset window heights.
    SwitchPresetWindowHeight {
        /// Id of the window whose height to switch.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Switch between preset window heights backwards.
    SwitchPresetWindowHeightBack {
        /// Id of the window whose height to switch.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Toggle the maximized state of the focused column.
    MaximizeColumn {},
    /// Toggle the maximized-to-edges state of the focused window.
    MaximizeWindowToEdges {
        /// Id of the window to maximize.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Change the width of the focused column.
    SetColumnWidth {
        /// How to change the width.
        #[cfg_attr(feature = "clap", arg(allow_hyphen_values = true))]
        change: SizeChange,
    },
    /// Expand the focused column to space not taken up by other fully visible columns.
    ExpandColumnToAvailableWidth {},
    /// Switch between keyboard layouts.
    SwitchLayout {
        /// Layout to switch to.
        #[cfg_attr(feature = "clap", arg())]
        layout: LayoutSwitchTarget,
    },
    /// Show the hotkey overlay.
    ShowHotkeyOverlay {},
    /// Move the focused workspace to the monitor to the left.
    MoveWorkspaceToMonitorLeft {},
    /// Move the focused workspace to the monitor to the right.
    MoveWorkspaceToMonitorRight {},
    /// Move the focused workspace to the monitor below.
    MoveWorkspaceToMonitorDown {},
    /// Move the focused workspace to the monitor above.
    MoveWorkspaceToMonitorUp {},
    /// Move the focused workspace to the previous monitor.
    MoveWorkspaceToMonitorPrevious {},
    /// Move the focused workspace to the next monitor.
    MoveWorkspaceToMonitorNext {},
    /// Move a workspace to a specific monitor.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Move the focused workspace to a specific monitor")
    )]
    MoveWorkspaceToMonitor {
        /// The target output name.
        #[cfg_attr(feature = "clap", arg())]
        output: String,

        // Reference (index or name) of the workspace to move.
        ///
        /// If `None`, uses the focused workspace.
        #[cfg_attr(feature = "clap", arg(long))]
        reference: Option<WorkspaceReferenceArg>,
    },
    /// Toggle a debug tint on windows.
    ToggleDebugTint {},
    /// Toggle visualization of render element opaque regions.
    DebugToggleOpaqueRegions {},
    /// Toggle visualization of output damage.
    DebugToggleDamage {},
    /// Toggle the touchpad on/off at runtime.
    ToggleTouchpad {},
    /// Move the focused window between the floating and the tiling layout.
    ToggleWindowFloating {
        /// Id of the window to move.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Move the focused window to the floating layout.
    MoveWindowToFloating {
        /// Id of the window to move.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Move the focused window to the tiling layout.
    MoveWindowToTiling {
        /// Id of the window to move.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Switches focus to the floating layout.
    FocusFloating {},
    /// Switches focus to the tiling layout.
    FocusTiling {},
    /// Toggles the focus between the floating and the tiling layout.
    SwitchFocusBetweenFloatingAndTiling {},
    /// Move a floating window on screen.
    #[cfg_attr(feature = "clap", clap(about = "Move the floating window on screen"))]
    MoveFloatingWindow {
        /// Id of the window to move.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,

        /// How to change the X position.
        #[serde(default = "default_position_change")]
        #[cfg_attr(
            feature = "clap",
            arg(short, long, default_value = "+0", allow_hyphen_values = true)
        )]
        x: PositionChange,

        /// How to change the Y position.
        #[serde(default = "default_position_change")]
        #[cfg_attr(
            feature = "clap",
            arg(short, long, default_value = "+0", allow_hyphen_values = true)
        )]
        y: PositionChange,
    },
    /// Reveal a window hidden behind a shell-drawn launch placeholder card.
    ///
    /// The shell sends this once its card has expanded to cover the window's final rect,
    /// so the real window can be shown without leaking it behind the smaller card.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Reveal a window hidden behind a shell launch placeholder")
    )]
    FinishLaunchPlaceholder {
        /// Id of the window to reveal.
        ///
        /// If `None`, reveals every hidden window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Enable or disable niri's native window arrangement for interactive moves.
    ///
    /// When disabled, dragging a window still moves it under the pointer and emits
    /// `InteractiveMove` events, but releasing restores it to its original layout position
    /// instead of inserting it into columns. A shell-side zone tool (for example Dux Zones)
    /// can then place the window itself without the two arrangements fighting.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Enable or disable niri's native interactive-move window arrangement")
    )]
    SetNativeWindowArrangement {
        /// Whether native window arrangement is enabled.
        #[cfg_attr(feature = "clap", arg(long, action = clap::ArgAction::Set))]
        enabled: bool,
    },
    /// Toggle the opacity of a window.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Toggle the opacity of the focused window")
    )]
    ToggleWindowRuleOpacity {
        /// Id of the window.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Set the dynamic cast target to a window.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Set the dynamic cast target to the focused window")
    )]
    SetDynamicCastWindow {
        /// Id of the window to target.
        ///
        /// If `None`, uses the focused window.
        #[cfg_attr(feature = "clap", arg(long))]
        id: Option<u64>,
    },
    /// Set the dynamic cast target to a monitor.
    #[cfg_attr(
        feature = "clap",
        clap(about = "Set the dynamic cast target to the focused monitor")
    )]
    SetDynamicCastMonitor {
        /// Name of the output to target.
        ///
        /// If `None`, uses the focused output.
        #[cfg_attr(feature = "clap", arg())]
        output: Option<String>,
    },
    /// Clear the dynamic cast target, making it show nothing.
    ClearDynamicCastTarget {},
    /// Stop a PipeWire screencast.
    ///
    /// wlr-screencopy screencasts cannot currently be stopped via IPC.
    StopCast {
        /// Session ID of the screencast to stop.
        ///
        /// If the session has multiple screencast streams, this will stop all of them.
        #[cfg_attr(feature = "clap", arg(long))]
        session_id: u64,
    },
    /// Toggle (open/close) the Overview.
    ToggleOverview {},
    /// Open the Overview.
    OpenOverview {},
    /// Close the Overview.
    CloseOverview {},
    /// Toggle urgent status of a window.
    ToggleWindowUrgent {
        /// Id of the window to toggle urgent.
        #[cfg_attr(feature = "clap", arg(long))]
        id: u64,
    },
    /// Set urgent status of a window.
    SetWindowUrgent {
        /// Id of the window to set urgent.
        #[cfg_attr(feature = "clap", arg(long))]
        id: u64,
    },
    /// Unset urgent status of a window.
    UnsetWindowUrgent {
        /// Id of the window to unset urgent.
        #[cfg_attr(feature = "clap", arg(long))]
        id: u64,
    },
    /// Reload the config file.
    ///
    /// Can be useful for scripts changing the config file, to avoid waiting the small duration for
    /// niri's config file watcher to notice the changes.
    LoadConfigFile {
        /// Path of a new config file to load.
        ///
        /// If unset, reloads the current config file.
        #[cfg_attr(feature = "clap", arg(long))]
        path: Option<String>,
    },
    /// Force-send frame callbacks to all windows.
    ///
    /// Can be useful to get currently-invisible windows to redraw,
    /// e.g. after changing between light and dark style.
    ForceSendFrameCallbacks {},
}

/// Change in window or column size.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum SizeChange {
    /// Set the size in logical pixels.
    SetFixed(i32),
    /// Set the size as a proportion of the working area.
    SetProportion(f64),
    /// Add or subtract to the current size in logical pixels.
    AdjustFixed(i32),
    /// Add or subtract to the current size as a proportion of the working area.
    AdjustProportion(f64),
}

/// Change in floating window position.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum PositionChange {
    /// Set the position in logical pixels.
    SetFixed(f64),
    /// Set the position as a proportion of the working area.
    SetProportion(f64),
    /// Add or subtract to the current position in logical pixels.
    AdjustFixed(f64),
    /// Add or subtract to the current position as a proportion of the working area.
    AdjustProportion(f64),
}

/// Workspace reference (id, index or name) to operate on.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum WorkspaceReferenceArg {
    /// Id of the workspace.
    Id(u64),
    /// Index of the workspace.
    Index(u8),
    /// Name of the workspace.
    Name(String),
}

/// Layout to switch to.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum LayoutSwitchTarget {
    /// The next configured layout.
    Next,
    /// The previous configured layout.
    Prev,
    /// The specific layout by index.
    Index(u8),
}

/// How windows display in a column.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum ColumnDisplay {
    /// Windows are tiled vertically across the working area height.
    Normal,
    /// Windows are in tabs.
    Tabbed,
}

/// Output actions that niri can perform.
// Variants in this enum should match the spelling of the ones in niri-config. Most thigs from
// niri-config should be present here.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "clap", derive(clap::Parser))]
#[cfg_attr(feature = "clap", command(subcommand_value_name = "ACTION"))]
#[cfg_attr(feature = "clap", command(subcommand_help_heading = "Actions"))]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum OutputAction {
    /// Turn off the output.
    Off,
    /// Turn on the output.
    On,
    /// Set the output mode.
    Mode {
        /// Mode to set, or "auto" for automatic selection.
        ///
        /// Run `niri msg outputs` to see the available modes.
        #[cfg_attr(feature = "clap", arg())]
        mode: ModeToSet,
    },
    /// Set a custom output mode.
    CustomMode {
        /// Custom mode to set.
        #[cfg_attr(feature = "clap", arg())]
        mode: ConfiguredMode,
    },
    /// Set a custom VESA CVT modeline.
    #[cfg_attr(feature = "clap", arg())]
    Modeline {
        /// The rate at which pixels are drawn in MHz.
        #[cfg_attr(feature = "clap", arg())]
        clock: f64,
        /// Horizontal active pixels.
        #[cfg_attr(feature = "clap", arg())]
        hdisplay: u16,
        /// Horizontal sync pulse start position in pixels.
        #[cfg_attr(feature = "clap", arg())]
        hsync_start: u16,
        /// Horizontal sync pulse end position in pixels.
        #[cfg_attr(feature = "clap", arg())]
        hsync_end: u16,
        /// Total horizontal number of pixels before resetting the horizontal drawing position to
        /// zero.
        #[cfg_attr(feature = "clap", arg())]
        htotal: u16,

        /// Vertical active pixels.
        #[cfg_attr(feature = "clap", arg())]
        vdisplay: u16,
        /// Vertical sync pulse start position in pixels.
        #[cfg_attr(feature = "clap", arg())]
        vsync_start: u16,
        /// Vertical sync pulse end position in pixels.
        #[cfg_attr(feature = "clap", arg())]
        vsync_end: u16,
        /// Total vertical number of pixels before resetting the vertical drawing position to zero.
        #[cfg_attr(feature = "clap", arg())]
        vtotal: u16,
        /// Horizontal sync polarity: "+hsync" or "-hsync".
        #[cfg_attr(feature = "clap", arg(allow_hyphen_values = true))]
        hsync_polarity: HSyncPolarity,
        /// Vertical sync polarity: "+vsync" or "-vsync".
        #[cfg_attr(feature = "clap", arg(allow_hyphen_values = true))]
        vsync_polarity: VSyncPolarity,
    },
    /// Set the output scale.
    Scale {
        /// Scale factor to set, or "auto" for automatic selection.
        #[cfg_attr(feature = "clap", arg())]
        scale: ScaleToSet,
    },
    /// Set the output transform.
    Transform {
        /// Transform to set, counter-clockwise.
        #[cfg_attr(feature = "clap", arg())]
        transform: Transform,
    },
    /// Set the output position.
    Position {
        /// Position to set, or "auto" for automatic selection.
        #[cfg_attr(feature = "clap", command(subcommand))]
        position: PositionToSet,
    },
    /// Set the variable refresh rate mode.
    Vrr {
        /// Variable refresh rate mode to set.
        #[cfg_attr(feature = "clap", command(flatten))]
        vrr: VrrToSet,
    },
    /// Set the maximum bits per channel (bit depth).
    MaxBpc {
        /// Maximum bits per channel to set.
        #[cfg_attr(feature = "clap", arg())]
        max_bpc: MaxBpc,
    },
    /// Set or clear the SDR panel color calibration 3D LUT.
    ColorLut {
        /// Path to a `.cube` 3D LUT file. Omit to clear the LUT.
        #[cfg_attr(feature = "clap", arg())]
        path: Option<String>,
    },
}

/// Output mode to set.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum ModeToSet {
    /// Niri will pick the mode automatically.
    Automatic,
    /// Specific mode.
    Specific(ConfiguredMode),
}

/// Output mode as set in the config file.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct ConfiguredMode {
    /// Width in physical pixels.
    pub width: u16,
    /// Height in physical pixels.
    pub height: u16,
    /// Refresh rate.
    pub refresh: Option<f64>,
}

/// Modeline horizontal syncing polarity.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum HSyncPolarity {
    /// Positive polarity.
    PHSync,
    /// Negative polarity.
    NHSync,
}

/// Modeline vertical syncing polarity.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum VSyncPolarity {
    /// Positive polarity.
    PVSync,
    /// Negative polarity.
    NVSync,
}

/// Output scale to set.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum ScaleToSet {
    /// Niri will pick the scale automatically.
    Automatic,
    /// Specific scale.
    Specific(f64),
}

/// Output position to set.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "clap", derive(clap::Subcommand))]
#[cfg_attr(feature = "clap", command(subcommand_value_name = "POSITION"))]
#[cfg_attr(feature = "clap", command(subcommand_help_heading = "Position Values"))]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum PositionToSet {
    /// Position the output automatically.
    #[cfg_attr(feature = "clap", command(name = "auto"))]
    Automatic,
    /// Set a specific position.
    #[cfg_attr(feature = "clap", command(name = "set"))]
    Specific(ConfiguredPosition),
}

/// Output position as set in the config file.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "clap", derive(clap::Args))]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct ConfiguredPosition {
    /// Logical X position.
    pub x: i32,
    /// Logical Y position.
    pub y: i32,
}

/// Output VRR to set.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "clap", derive(clap::Args))]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct VrrToSet {
    /// Whether to enable variable refresh rate.
    #[cfg_attr(
        feature = "clap",
        arg(
            value_name = "ON|OFF",
            action = clap::ArgAction::Set,
            value_parser = clap::builder::BoolishValueParser::new(),
            hide_possible_values = true,
        ),
    )]
    pub vrr: bool,
    /// Only enable when the output shows a window matching the variable-refresh-rate window rule.
    #[serde(default)]
    #[cfg_attr(feature = "clap", arg(long))]
    pub on_demand: bool,
}

/// Connected output.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct Output {
    /// Name of the output.
    pub name: String,
    /// Textual description of the manufacturer.
    pub make: String,
    /// Textual description of the model.
    pub model: String,
    /// Serial of the output, if known.
    pub serial: Option<String>,
    /// Physical width and height of the output in millimeters, if known.
    pub physical_size: Option<(u32, u32)>,
    /// Available modes for the output.
    pub modes: Vec<Mode>,
    /// Index of the current mode in [`Self::modes`].
    ///
    /// `None` if the output is disabled.
    pub current_mode: Option<usize>,
    /// Whether the current_mode is a custom mode.
    pub is_custom_mode: bool,
    /// Whether the output supports variable refresh rate.
    pub vrr_supported: bool,
    /// Whether variable refresh rate is enabled on the output.
    pub vrr_enabled: bool,
    /// Logical output information.
    ///
    /// `None` if the output is not mapped to any logical output (for example, if it is disabled).
    pub logical: Option<LogicalOutput>,
    /// Maximum bits per channel (bit depth), if known.
    pub max_bpc: Option<u8>,
    /// Whether the driver and the sink can do HDR on this output, if known.
    ///
    /// `None` when the backend can't report it (headless, winit).
    #[serde(default)]
    pub hdr_supported: Option<bool>,
    /// Whether the output is currently signalling HDR (BT.2020 + PQ metadata).
    #[serde(default)]
    pub hdr_active: Option<bool>,
    /// Configured HDR mode (`auto` or `on`), if the output has an `hdr` block configured.
    #[serde(default)]
    pub hdr_mode: Option<HdrMode>,
    /// Configured SDR reference white luminance in cd/m², if configured.
    #[serde(default)]
    pub reference_luminance: Option<f64>,
    /// Sink's desired content max luminance from EDID, in cd/m².
    #[serde(default)]
    pub hdr_max_luminance: Option<u32>,
    /// Sink's desired content min luminance from EDID, in 0.0001 cd/m² units.
    #[serde(default)]
    pub hdr_min_luminance: Option<u32>,
    /// Sink's desired content max frame-average luminance from EDID, in cd/m².
    #[serde(default)]
    pub hdr_max_fall: Option<u32>,
}

/// Configured HDR mode of an output.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum HdrMode {
    /// HDR is signalled only while fullscreen HDR content is shown.
    Auto,
    /// The output stays in HDR at all times.
    On,
}

/// Output mode.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct Mode {
    /// Width in physical pixels.
    pub width: u16,
    /// Height in physical pixels.
    pub height: u16,
    /// Refresh rate in millihertz.
    pub refresh_rate: u32,
    /// Whether this mode is preferred by the monitor.
    pub is_preferred: bool,
}

/// Logical output in the compositor's coordinate space.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct LogicalOutput {
    /// Logical X position.
    pub x: i32,
    /// Logical Y position.
    pub y: i32,
    /// Width in logical pixels.
    pub width: u32,
    /// Height in logical pixels.
    pub height: u32,
    /// Scale factor.
    pub scale: f64,
    /// Transform.
    pub transform: Transform,
}

/// Which windows to consider when picking a recently focused window.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum RecentWindowsScope {
    /// All windows.
    All,
    /// Windows on the active output.
    Output,
    /// Windows on the active workspace.
    Workspace,
}

/// Additional filter for the windows considered when picking a recently focused window.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum RecentWindowsFilter {
    /// All windows.
    All,
    /// Windows with the same app id as the focused window.
    AppId,
}

/// Output transform, which goes counter-clockwise.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum Transform {
    /// Untransformed.
    Normal,
    /// Rotated by 90°.
    #[serde(rename = "90")]
    _90,
    /// Rotated by 180°.
    #[serde(rename = "180")]
    _180,
    /// Rotated by 270°.
    #[serde(rename = "270")]
    _270,
    /// Flipped horizontally.
    Flipped,
    /// Rotated by 90° and flipped horizontally.
    #[cfg_attr(feature = "clap", value(name("flipped-90")))]
    Flipped90,
    /// Flipped vertically.
    #[cfg_attr(feature = "clap", value(name("flipped-180")))]
    Flipped180,
    /// Rotated by 270° and flipped horizontally.
    #[cfg_attr(feature = "clap", value(name("flipped-270")))]
    Flipped270,
}

/// Output maximum bits per channel.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum MaxBpc {
    /// 6-bit.
    #[serde(rename = "6")]
    _6 = 6,
    /// 8-bit.
    #[default]
    #[serde(rename = "8")]
    _8 = 8,
    /// 10-bit.
    #[serde(rename = "10")]
    _10 = 10,
    /// 12-bit.
    #[serde(rename = "12")]
    _12 = 12,
    /// 14-bit.
    #[serde(rename = "14")]
    _14 = 14,
    /// 16-bit.
    #[serde(rename = "16")]
    _16 = 16,
}

/// Toplevel window.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct Window {
    /// Unique id of this window.
    ///
    /// This id remains constant while this window is open.
    ///
    /// Do not assume that window ids will always increase without wrapping, or start at 1. That is
    /// an implementation detail subject to change. For example, ids may change to be randomly
    /// generated for each new window.
    pub id: u64,
    /// Title, if set.
    pub title: Option<String>,
    /// Application ID, if set.
    pub app_id: Option<String>,
    /// Process ID that created the Wayland connection for this window, if known.
    ///
    /// Currently, windows created by xdg-desktop-portal-gnome will have a `None` PID, but this may
    /// change in the future.
    pub pid: Option<i32>,
    /// Id of the workspace this window is on, if any.
    pub workspace_id: Option<u64>,
    /// Whether this window is currently focused.
    ///
    /// There can be either one focused window or zero (e.g. when a layer-shell surface has focus).
    pub is_focused: bool,
    /// Whether this window is currently floating.
    ///
    /// If the window isn't floating then it is in the tiling layout.
    pub is_floating: bool,
    /// Whether this window is minimized and absent from the visible layout.
    ///
    /// Minimized windows remain open and retain their id. They have no workspace or layout
    /// position and are never focused.
    #[serde(default)]
    pub is_minimized: bool,
    /// Whether this window requests your attention.
    pub is_urgent: bool,
    /// Position- and size-related properties of the window.
    pub layout: WindowLayout,
    /// Timestamp when the window was most recently focused.
    ///
    /// This timestamp is intended for most-recently-used window switchers, i.e. Alt-Tab. It only
    /// updates after some debounce time so that quick window switching doesn't mark intermediate
    /// windows as recently focused.
    ///
    /// The timestamp comes from the monotonic clock.
    pub focus_timestamp: Option<Timestamp>,
}

/// A moment in time.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct Timestamp {
    /// Number of whole seconds.
    pub secs: u64,
    /// Fractional part of the timestamp in nanoseconds (10<sup>-9</sup> seconds).
    pub nanos: u32,
}

/// Position- and size-related properties of a [`Window`].
///
/// Optional properties will be unset for some windows, do not rely on them being present. Whether
/// some optional properties are present or absent for certain window types may change across niri
/// releases.
///
/// All sizes and positions are in *logical pixels* unless stated otherwise. Logical sizes may be
/// fractional. For example, at 1.25 monitor scale, a 2-physical-pixel-wide window border is 1.6
/// logical pixels wide.
///
/// This struct contains positions and sizes both for full tiles ([`Self::tile_size`],
/// [`Self::tile_pos_in_workspace_view`]) and the window geometry ([`Self::window_size`],
/// [`Self::window_offset_in_tile`]). For visual displays, use the tile properties, as they
/// correspond to what the user visually considers "window". The window properties on the other
/// hand are mainly useful when you need to know the underlying Wayland window sizes, e.g. for
/// application debugging.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct WindowLayout {
    /// Location of a tiled window within a workspace: (column index, tile index in column).
    ///
    /// The indices are 1-based, i.e. the leftmost column is at index 1 and the topmost tile in a
    /// column is at index 1. This is consistent with [`Action::FocusColumn`] and
    /// [`Action::FocusWindowInColumn`].
    pub pos_in_scrolling_layout: Option<(usize, usize)>,
    /// Size of the tile this window is in, including decorations like borders.
    pub tile_size: (f64, f64),
    /// Size of the window's visual geometry itself.
    ///
    /// Does not include niri decorations like borders.
    ///
    /// Currently, Wayland toplevel windows can only be integer-sized in logical pixels, even
    /// though it doesn't necessarily align to physical pixels.
    pub window_size: (i32, i32),
    /// Tile position within the current view of the workspace.
    ///
    /// This is the same "workspace view" as in gradients' `relative-to` in the niri config.
    pub tile_pos_in_workspace_view: Option<(f64, f64)>,
    /// Location of the window's visual geometry within its tile.
    ///
    /// This includes things like border sizes. For fullscreened fixed-size windows this includes
    /// the distance from the corner of the black backdrop to the corner of the (centered) window
    /// contents.
    pub window_offset_in_tile: (f64, f64),
    /// Temporary visual upward translation applied by the compositor (e.g. keyboard avoidance).
    ///
    /// `tile_pos_in_workspace_view` and `window_offset_in_tile` stay unchanged; subtract this
    /// from the window's Y position to get its visual output position. Omitted when zero.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub lift_y: f64,
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

/// Output configuration change result.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum OutputConfigChanged {
    /// The target output was connected and the change was applied.
    Applied,
    /// The target output was not found, the change will be applied when it is connected.
    OutputWasMissing,
}

/// A workspace.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct Workspace {
    /// Unique id of this workspace.
    ///
    /// This id remains constant regardless of the workspace moving around and across monitors.
    ///
    /// Do not assume that workspace ids will always increase without wrapping, or start at 1. That
    /// is an implementation detail subject to change. For example, ids may change to be randomly
    /// generated for each new workspace.
    pub id: u64,
    /// Index of the workspace on its monitor.
    ///
    /// This is the same index you can use for requests like `niri msg action focus-workspace`.
    ///
    /// This index *will change* as you move and re-order workspace. It is merely the workspace's
    /// current position on its monitor. Workspaces on different monitors can have the same index.
    ///
    /// If you need a unique workspace id that doesn't change, see [`Self::id`].
    pub idx: u8,
    /// Optional name of the workspace.
    pub name: Option<String>,
    /// Name of the output that the workspace is on.
    ///
    /// Can be `None` if no outputs are currently connected.
    pub output: Option<String>,
    /// Whether the workspace currently has an urgent window in its output.
    pub is_urgent: bool,
    /// Whether the workspace is currently active on its output.
    ///
    /// Every output has one active workspace, the one that is currently visible on that output.
    pub is_active: bool,
    /// Whether the workspace is currently focused.
    ///
    /// There's only one focused workspace across all outputs.
    pub is_focused: bool,
    /// Id of the active window on this workspace, if any.
    pub active_window_id: Option<u64>,
}

/// Configured keyboard layouts.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct KeyboardLayouts {
    /// XKB names of the configured layouts.
    pub names: Vec<String>,
    /// Index of the currently active layout in `names`.
    pub current_idx: u8,
}

/// A layer-shell layer.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum Layer {
    /// The background layer.
    Background,
    /// The bottom layer.
    Bottom,
    /// The top layer.
    Top,
    /// The overlay layer.
    Overlay,
}

/// Keyboard interactivity modes for a layer-shell surface.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum LayerSurfaceKeyboardInteractivity {
    /// Surface cannot receive keyboard focus.
    None,
    /// Surface receives keyboard focus whenever possible.
    Exclusive,
    /// Surface receives keyboard focus on demand, e.g. when clicked.
    OnDemand,
}

/// A layer-shell surface.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct LayerSurface {
    /// Namespace provided by the layer-shell client.
    pub namespace: String,
    /// Name of the output the surface is on.
    pub output: String,
    /// Layer that the surface is on.
    pub layer: Layer,
    /// The surface's keyboard interactivity mode.
    pub keyboard_interactivity: LayerSurfaceKeyboardInteractivity,
}

/// A screencast.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub struct Cast {
    /// Stream ID of the screencast that uniquely identifies it.
    pub stream_id: u64,
    /// Session ID of the screencast.
    ///
    /// A session can have multiple screencast streams. Then multiple `Cast`s will have the same
    /// `session_id`. Though, usually there's only one stream per session.
    ///
    /// Do not confuse `session_id` with [`stream_id`](Self::stream_id).
    pub session_id: u64,
    /// Kind of this screencast.
    pub kind: CastKind,
    /// Target being captured.
    pub target: CastTarget,
    /// Whether this is a Dynamic Cast Target screencast.
    ///
    /// Meaning that actions like `SetDynamicCastWindow` will act on this screencast.
    ///
    /// Keep in mind that the target can change even if this is `false`.
    pub is_dynamic_target: bool,
    /// Whether the cast is currently streaming frames.
    ///
    /// This can be `false` for example when switching away to a different scene in OBS, which
    /// pauses the stream.
    pub is_active: bool,
    /// Process ID of the screencast consumer, if known.
    ///
    /// Currently, only wlr-screencopy screencasts can have a pid.
    pub pid: Option<i32>,
    /// PipeWire node ID of the screencast stream.
    ///
    /// This is `None` for wlr-screencopy casts, and also for PipeWire casts before the node is
    /// created (when the cast is just starting up).
    pub pw_node_id: Option<u32>,
}

/// Kind of screencast.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum CastKind {
    /// PipeWire screencast, typically via xdg-desktop-portal-gnome.
    PipeWire,
    /// wlr-screencopy protocol screencast.
    ///
    /// Tools like wf-recorder, and the xdg-desktop-portal-wlr portal.
    ///
    /// Only wlr-screencopy with damage tracking is reported here. Screencopy without damage is
    /// treated as a regular screenshot and not reported as a screencast.
    WlrScreencopy,
    /// ext-image-copy-capture protocol screencast.
    ///
    /// Tools like wayvnc, wl-mirror, and the xdg-desktop-portal-wlr portal.
    ///
    /// A client capturing both an output and the cursor creates two sessions, which are reported
    /// as two `Cast`s sharing one [`session_id`](Cast::session_id).
    ///
    /// A session is reported once it requests its second frame. Sessions requesting only one
    /// frame are treated as regular screenshots (e.g. grim) and not reported as screencasts.
    ExtImageCopyCapture,
    /// ext-image-copy-capture protocol cursor screencast.
    ///
    /// `Cast`s of this kind show the image of the cursor and cursor position. Their
    /// [`target`](Cast::target) indicates the output or window that the cursor is captured over.
    ///
    /// Like [`ExtImageCopyCapture`](CastKind::ExtImageCopyCapture), reported once the session
    /// requests its second frame.
    ExtImageCopyCaptureCursor,
}

/// Target of a screencast.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum CastTarget {
    /// The target is not yet set, or was cleared.
    Nothing {},
    /// Casting an output.
    Output {
        /// Name of the screencasted output.
        name: String,
    },
    /// Casting a window.
    Window {
        /// ID of the screencasted window.
        id: u64,
    },
}

/// Phase of an interactive window move reported through [`Event::InteractiveMove`].
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum InteractiveMovePhase {
    /// The move started; the pointer grabbed the window.
    Begin,
    /// The pointer moved the window.
    Update,
    /// The move ended; the window is where it was dropped.
    End,
    /// The touch sequence was cancelled (not a drop).
    ///
    /// The compositor clears the interactive-move state and publishes the layout, but the
    /// window was not intentionally dropped. Shells must not apply a snap-zone drop for this
    /// terminal phase and should just discard their move UI.
    Cancel,
}

/// Phase of a continuous edge gesture reported through [`Event::EdgeGestureProgress`].
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum EdgeGesturePhase {
    /// The gesture was recognized and started driving its target.
    Begin,
    /// The gesture moved.
    Update,
    /// The gesture ended; the progress is the committed result.
    End,
}

/// A compositor event.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
pub enum Event {
    /// The workspace configuration has changed.
    WorkspacesChanged {
        /// The new workspace configuration.
        ///
        /// This configuration completely replaces the previous configuration. I.e. if any
        /// workspaces are missing from here, then they were deleted.
        workspaces: Vec<Workspace>,
    },
    /// The workspace urgency changed.
    WorkspaceUrgencyChanged {
        /// Id of the workspace.
        id: u64,
        /// Whether this workspace has an urgent window.
        urgent: bool,
    },
    /// A workspace was activated on an output.
    ///
    /// This doesn't always mean the workspace became focused, just that it's now the active
    /// workspace on its output. All other workspaces on the same output become inactive.
    WorkspaceActivated {
        /// Id of the newly active workspace.
        id: u64,
        /// Whether this workspace also became focused.
        ///
        /// If `true`, this is now the single focused workspace. All other workspaces are no longer
        /// focused, but they may remain active on their respective outputs.
        focused: bool,
    },
    /// An active window changed on a workspace.
    WorkspaceActiveWindowChanged {
        /// Id of the workspace on which the active window changed.
        workspace_id: u64,
        /// Id of the new active window, if any.
        active_window_id: Option<u64>,
    },
    /// The window configuration has changed.
    WindowsChanged {
        /// The new window configuration.
        ///
        /// This configuration completely replaces the previous configuration. I.e. if any windows
        /// are missing from here, then they were closed.
        windows: Vec<Window>,
    },
    /// A new toplevel window was opened, or an existing toplevel window changed.
    WindowOpenedOrChanged {
        /// The new or updated window.
        ///
        /// If the window is focused, all other windows are no longer focused.
        window: Window,
    },
    /// A toplevel window is being initially configured, before its first buffer.
    ///
    /// The tile position and size are a prediction for the window's eventual tile
    /// on the target workspace, so a shell can start a launch placeholder early.
    WindowPending {
        /// The toplevel's app ID.
        app_id: String,
        /// ID of the target workspace.
        workspace_id: u64,
        /// Name of the target output.
        output: String,
        /// Predicted tile position in the workspace view.
        tile_pos: [f64; 2],
        /// Predicted tile size.
        tile_size: [f64; 2],
    },
    /// A toplevel window was closed.
    WindowClosed {
        /// Id of the removed window.
        id: u64,
    },
    /// Window focus changed.
    ///
    /// All other windows are no longer focused.
    WindowFocusChanged {
        /// Id of the newly focused window, or `None` if no window is now focused.
        id: Option<u64>,
    },
    /// Window focus timestamp changed.
    ///
    /// This event is separate from [`Event::WindowFocusChanged`] because the focus timestamp only
    /// updates after some debounce time so that quick window switching doesn't mark intermediate
    /// windows as recently focused.
    WindowFocusTimestampChanged {
        /// Id of the window.
        id: u64,
        /// The new focus timestamp.
        focus_timestamp: Option<Timestamp>,
    },
    /// Window urgency changed.
    WindowUrgencyChanged {
        /// Id of the window.
        id: u64,
        /// The new urgency state of the window.
        urgent: bool,
    },
    /// The layout of one or more windows has changed.
    WindowLayoutsChanged {
        /// Pairs consisting of a window id and new layout information for the window.
        changes: Vec<(u64, WindowLayout)>,
    },
    /// The configured keyboard layouts have changed.
    KeyboardLayoutsChanged {
        /// The new keyboard layout configuration.
        keyboard_layouts: KeyboardLayouts,
    },
    /// The keyboard layout switched.
    KeyboardLayoutSwitched {
        /// Index of the newly active layout.
        idx: u8,
    },
    /// The overview was opened or closed.
    OverviewOpenedOrClosed {
        /// The new state of the overview.
        is_open: bool,
    },
    /// The configuration was reloaded.
    ///
    /// You will always receive this event when connecting to the event stream, indicating the last
    /// config load attempt.
    ConfigLoaded {
        /// Whether the loading failed.
        ///
        /// For example, the config file couldn't be parsed.
        failed: bool,
    },
    /// A screenshot was captured.
    ScreenshotCaptured {
        /// The file path where the screenshot was saved, if it was written to disk.
        ///
        /// If `None`, the screenshot was either only copied to the clipboard, or the path couldn't
        /// be converted to a `String` (e.g. contained invalid UTF-8 bytes).
        path: Option<String>,
    },
    /// The screencasts have changed.
    CastsChanged {
        /// The new screencast information.
        ///
        /// This configuration completely replaces the previous configuration. I.e. if any casts
        /// are missing from here, then they were stopped.
        casts: Vec<Cast>,
    },
    /// A screencast started, or an existing cast changed.
    CastStartedOrChanged {
        /// The cast that started or changed.
        cast: Cast,
    },
    /// A screencast stopped.
    CastStopped {
        /// Stream ID of the stopped screencast.
        stream_id: u64,
    },
    /// Live progress of an edge gesture the compositor is driving, so shells can animate
    /// along with it. Sent for every update of the output's edge gesture.
    EdgeGestureProgress {
        /// Output connector name.
        output: String,
        /// Edge the gesture started on.
        zone: DockEdge,
        /// Normalized progress from 0.0 (not started) to 1.0 (fully committed).
        progress: f64,
        /// Current gesture velocity in progress units per second, signed.
        velocity: f64,
        /// `begin` on the first event, `update` for the rest, `end` on the final one.
        phase: EdgeGesturePhase,
    },
    /// Hint emitted when an edge gesture requires a follow-up action (for example,
    /// the first bottom-edge upward swipe while a fullscreen window is focused).
    EdgeGestureHint {
        /// Output connector name.
        output: String,
        /// Edge the gesture started on.
        zone: DockEdge,
        /// Machine-readable hint identifier (e.g. `"fullscreen-overview-confirm"`).
        hint: String,
    },
    /// The user long-pressed the collapsed dock pill on the bottom edge to reveal the dock.
    DockRevealRequested {
        /// Output connector name.
        output: String,
    },
    /// Live progress of a collapsed dock pill gesture so shells can animate along with it.
    DockPillGesture {
        /// Output connector name.
        output: String,
        /// Gesture kind: `hold`, `up`, `left`, or `right`.
        kind: String,
        /// Gesture phase: `begin`, `update`, `end`, or `cancel`.
        phase: String,
        /// Normalized progress from 0.0 to 1.0.
        progress: f64,
    },
    /// The window is being moved interactively, in output-local logical coordinates.
    ///
    /// Shells use this to highlight the drop zone under the pointer without reading the input
    /// devices themselves.
    InteractiveMove {
        /// Id of the window being moved.
        window_id: u64,
        /// Output connector name the window is over.
        output: String,
        /// Pointer position inside the output.
        x: f64,
        /// Pointer position inside the output.
        y: f64,
        /// `begin`, `update`, or `end`.
        phase: InteractiveMovePhase,
    },
    /// The user clicked the snap button of a compositor-drawn titlebar.
    ///
    /// The shell is expected to show its snap-zone picker anchored to the given rectangle (the
    /// button's rectangle in output-local logical coordinates).
    SsdZonePickerRequested {
        /// Id of the window whose titlebar was clicked.
        window_id: u64,
        /// Output connector name.
        output: String,
        /// Anchor rectangle x, inside the output.
        anchor_x: f64,
        /// Anchor rectangle y, inside the output.
        anchor_y: f64,
        /// Anchor rectangle width.
        anchor_w: f64,
        /// Anchor rectangle height.
        anchor_h: f64,
    },
    /// Touchpad toggled on/off via [`Action::ToggleTouchpad`].
    TouchpadToggled {
        /// Whether the touchpad is now enabled.
        ///
        /// Note that this only indicates the [`Action::ToggleTouchpad`] state. The touchpad can be
        /// disabled in hardware, or via `input { touchpad { off; } }`—this is not reflected here.
        on: bool,
    },
    /// A text-input-v3 client gained or lost edit focus.
    ///
    /// One-shot event: it is not part of the replicated event-stream state. The only field is
    /// `active`; no text, application, window, or coordinate information is included.
    TextInputActiveChanged {
        /// Whether a text-input client currently holds edit focus.
        active: bool,
    },
    /// The user tapped the focused text-input editor again.
    ///
    /// One-shot event: it is not part of the replicated event-stream state, it is only sent for
    /// a real short tap or left click on the surface tree that currently holds edit focus, and it
    /// carries no text, application, window, or coordinate information. Unlike
    /// [`Event::TextInputActiveChanged`], it is not deduplicated: a shell may hide its on-screen
    /// keyboard without the client re-requesting text input, so every fresh tap must be
    /// observable.
    TextInputRetapped {},
}

impl From<Duration> for Timestamp {
    fn from(value: Duration) -> Self {
        Timestamp {
            secs: value.as_secs(),
            nanos: value.subsec_nanos(),
        }
    }
}

impl From<Timestamp> for Duration {
    fn from(value: Timestamp) -> Self {
        Duration::new(value.secs, value.nanos)
    }
}

impl FromStr for WorkspaceReferenceArg {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let reference = if let Ok(index) = s.parse::<i32>() {
            if let Ok(idx) = u8::try_from(index) {
                Self::Index(idx)
            } else {
                return Err("workspace index must be between 0 and 255");
            }
        } else {
            Self::Name(s.to_string())
        };

        Ok(reference)
    }
}

impl FromStr for SizeChange {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once('%') {
            Some((value, empty)) => {
                if !empty.is_empty() {
                    return Err("trailing characters after '%' are not allowed");
                }

                match value.bytes().next() {
                    Some(b'-' | b'+') => {
                        let value = value.parse().map_err(|_| "error parsing value")?;
                        Ok(Self::AdjustProportion(value))
                    }
                    Some(_) => {
                        let value = value.parse().map_err(|_| "error parsing value")?;
                        Ok(Self::SetProportion(value))
                    }
                    None => Err("value is missing"),
                }
            }
            None => {
                let value = s;
                match value.bytes().next() {
                    Some(b'-' | b'+') => {
                        let value = value.parse().map_err(|_| "error parsing value")?;
                        Ok(Self::AdjustFixed(value))
                    }
                    Some(_) => {
                        let value = value.parse().map_err(|_| "error parsing value")?;
                        Ok(Self::SetFixed(value))
                    }
                    None => Err("value is missing"),
                }
            }
        }
    }
}

impl FromStr for PositionChange {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once('%') {
            Some((value, empty)) => {
                if !empty.is_empty() {
                    return Err("trailing characters after '%' are not allowed");
                }

                match value.bytes().next() {
                    Some(b'-' | b'+') => {
                        let value = value.parse().map_err(|_| "error parsing value")?;
                        Ok(Self::AdjustProportion(value))
                    }
                    Some(_) => {
                        let value = value.parse().map_err(|_| "error parsing value")?;
                        Ok(Self::SetProportion(value))
                    }
                    None => Err("value is missing"),
                }
            }
            None => {
                let value = s;
                match value.bytes().next() {
                    Some(b'-' | b'+') => {
                        let value = value.parse().map_err(|_| "error parsing value")?;
                        Ok(Self::AdjustFixed(value))
                    }
                    Some(_) => {
                        let value = value.parse().map_err(|_| "error parsing value")?;
                        Ok(Self::SetFixed(value))
                    }
                    None => Err("value is missing"),
                }
            }
        }
    }
}

impl FromStr for LayoutSwitchTarget {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "next" => Ok(Self::Next),
            "prev" => Ok(Self::Prev),
            other => match other.parse() {
                Ok(layout) => Ok(Self::Index(layout)),
                _ => Err(r#"invalid layout action, can be "next", "prev" or a layout index"#),
            },
        }
    }
}

impl FromStr for ColumnDisplay {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "normal" => Ok(Self::Normal),
            "tabbed" => Ok(Self::Tabbed),
            _ => Err(r#"invalid column display, can be "normal" or "tabbed""#),
        }
    }
}

impl FromStr for Transform {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "normal" => Ok(Self::Normal),
            "90" => Ok(Self::_90),
            "180" => Ok(Self::_180),
            "270" => Ok(Self::_270),
            "flipped" => Ok(Self::Flipped),
            "flipped-90" => Ok(Self::Flipped90),
            "flipped-180" => Ok(Self::Flipped180),
            "flipped-270" => Ok(Self::Flipped270),
            _ => Err(concat!(
                r#"invalid transform, can be "90", "180", "270", "#,
                r#""flipped", "flipped-90", "flipped-180" or "flipped-270""#
            )),
        }
    }
}

impl TryFrom<u8> for MaxBpc {
    type Error = &'static str;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            6 => Ok(MaxBpc::_6),
            8 => Ok(MaxBpc::_8),
            10 => Ok(MaxBpc::_10),
            12 => Ok(MaxBpc::_12),
            14 => Ok(MaxBpc::_14),
            16 => Ok(MaxBpc::_16),
            _ => Err("invalid max-bpc, can be 6, 8, 10, 12, 14, 16"),
        }
    }
}

impl FromStr for MaxBpc {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_from(s.parse::<u8>().unwrap_or_default())
    }
}

impl FromStr for Layer {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "background" => Ok(Self::Background),
            "bottom" => Ok(Self::Bottom),
            "top" => Ok(Self::Top),
            "overlay" => Ok(Self::Overlay),
            _ => Err("invalid layer, can be \"background\", \"bottom\", \"top\" or \"overlay\""),
        }
    }
}

impl FromStr for ModeToSet {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("auto") {
            return Ok(Self::Automatic);
        }

        let mode = s.parse()?;
        Ok(Self::Specific(mode))
    }
}

impl FromStr for ConfiguredMode {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let Some((width, rest)) = s.split_once('x') else {
            return Err("no 'x' separator found");
        };

        let (height, refresh) = match rest.split_once('@') {
            Some((height, refresh)) => (height, Some(refresh)),
            None => (rest, None),
        };

        let width = width.parse().map_err(|_| "error parsing width")?;
        let height = height.parse().map_err(|_| "error parsing height")?;
        let refresh = refresh
            .map(str::parse)
            .transpose()
            .map_err(|_| "error parsing refresh rate")?;

        Ok(Self {
            width,
            height,
            refresh,
        })
    }
}

impl FromStr for HSyncPolarity {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "+hsync" => Ok(Self::PHSync),
            "-hsync" => Ok(Self::NHSync),
            _ => Err(r#"invalid horizontal sync polarity, can be "+hsync" or "-hsync"#),
        }
    }
}

impl FromStr for VSyncPolarity {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "+vsync" => Ok(Self::PVSync),
            "-vsync" => Ok(Self::NVSync),
            _ => Err(r#"invalid vertical sync polarity, can be "+vsync" or "-vsync"#),
        }
    }
}

impl FromStr for ScaleToSet {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("auto") {
            return Ok(Self::Automatic);
        }

        let scale = s.parse().map_err(|_| "error parsing scale")?;
        Ok(Self::Specific(scale))
    }
}

macro_rules! ensure {
    ($cond:expr, $fmt:literal $($arg:tt)* ) => {
        if !$cond {
            return Err(format!($fmt $($arg)*));
        }
    };
}

impl OutputAction {
    /// Validates some required constraints on the modeline and custom mode.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            OutputAction::Modeline {
                hdisplay,
                hsync_start,
                hsync_end,
                htotal,
                vdisplay,
                vsync_start,
                vsync_end,
                vtotal,
                ..
            } => {
                ensure!(
                    hdisplay < hsync_start,
                    "hdisplay {} must be < hsync_start {}",
                    hdisplay,
                    hsync_start
                );
                ensure!(
                    hsync_start < hsync_end,
                    "hsync_start {} must be < hsync_end {}",
                    hsync_start,
                    hsync_end
                );
                ensure!(
                    hsync_end < htotal,
                    "hsync_end {} must be < htotal {}",
                    hsync_end,
                    htotal
                );
                ensure!(0 < *htotal, "htotal {} must be > 0", htotal);
                ensure!(
                    vdisplay < vsync_start,
                    "vdisplay {} must be < vsync_start {}",
                    vdisplay,
                    vsync_start
                );
                ensure!(
                    vsync_start < vsync_end,
                    "vsync_start {} must be < vsync_end {}",
                    vsync_start,
                    vsync_end
                );
                ensure!(
                    vsync_end < vtotal,
                    "vsync_end {} must be < vtotal {}",
                    vsync_end,
                    vtotal
                );
                ensure!(0 < *vtotal, "vtotal {} must be > 0", vtotal);
                Ok(())
            }
            OutputAction::CustomMode {
                mode: ConfiguredMode { refresh, .. },
            } => {
                if refresh.is_none() {
                    return Err("refresh rate is required for custom modes".to_string());
                }
                if let Some(refresh) = refresh {
                    if *refresh <= 0. {
                        return Err(format!("custom mode refresh rate {refresh} must be > 0"));
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_position_change() -> PositionChange {
    PositionChange::AdjustFixed(0.)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window_json() -> serde_json::Value {
        serde_json::json!({
            "id": 42,
            "title": "Document",
            "app_id": "editor",
            "pid": 1234,
            "workspace_id": 7,
            "is_focused": true,
            "is_floating": false,
            "is_urgent": false,
            "layout": {
                "pos_in_scrolling_layout": [1, 1],
                "tile_size": [800.0, 600.0],
                "window_size": [800, 600],
                "tile_pos_in_workspace_view": [0.0, 0.0],
                "window_offset_in_tile": [0.0, 0.0]
            },
            "focus_timestamp": null
        })
    }

    #[test]
    fn text_input_active_changed_has_exact_json() {
        for (active, wire) in [
            (true, r#"{"TextInputActiveChanged":{"active":true}}"#),
            (false, r#"{"TextInputActiveChanged":{"active":false}}"#),
        ] {
            let event = Event::TextInputActiveChanged { active };
            assert_eq!(serde_json::to_string(&event).unwrap(), wire);
            let back: Event = serde_json::from_str(wire).unwrap();
            assert!(matches!(
                back,
                Event::TextInputActiveChanged { active: decoded } if decoded == active
            ));
        }
    }

    #[test]
    fn text_input_retapped_has_exact_json() {
        let event = Event::TextInputRetapped {};
        let wire = r#"{"TextInputRetapped":{}}"#;
        assert_eq!(serde_json::to_string(&event).unwrap(), wire);
        let back: Event = serde_json::from_str(wire).unwrap();
        assert!(matches!(back, Event::TextInputRetapped {}));

        // The event must be a struct variant with an object payload, not a unit variant string.
        let json = serde_json::to_value(&event).unwrap();
        assert!(json["TextInputRetapped"].is_object());
        assert!(serde_json::from_str::<Event>(r#""TextInputRetapped""#).is_err());
    }

    #[test]
    fn dock_pill_gesture_round_trip_and_exact_json() {
        let event = Event::DockPillGesture {
            output: "eDP-1".to_owned(),
            kind: "left".to_owned(),
            phase: "update".to_owned(),
            progress: 0.5,
        };
        let wire = r#"{"DockPillGesture":{"output":"eDP-1","kind":"left","phase":"update","progress":0.5}}"#;
        assert_eq!(serde_json::to_string(&event).unwrap(), wire);
        let back: Event = serde_json::from_str(wire).unwrap();
        let Event::DockPillGesture {
            output,
            kind,
            phase,
            progress,
        } = back
        else {
            panic!("wrong variant");
        };
        assert_eq!(output, "eDP-1");
        assert_eq!(kind, "left");
        assert_eq!(phase, "update");
        assert_eq!(progress, 0.5);

        for (kind, phase) in [
            ("hold", "begin"),
            ("hold", "update"),
            ("hold", "end"),
            ("hold", "cancel"),
            ("up", "begin"),
            ("up", "update"),
            ("up", "end"),
            ("up", "cancel"),
            ("left", "update"),
            ("right", "end"),
        ] {
            let event = Event::DockPillGesture {
                output: "DP-1".to_owned(),
                kind: kind.to_owned(),
                phase: phase.to_owned(),
                progress: 0.25,
            };
            let json = serde_json::to_value(&event).unwrap();
            assert_eq!(json["DockPillGesture"]["kind"], kind);
            assert_eq!(json["DockPillGesture"]["phase"], phase);
            let back: Event = serde_json::from_value(json).unwrap();
            let Event::DockPillGesture {
                kind: kind_back,
                phase: phase_back,
                ..
            } = back
            else {
                panic!("wrong variant");
            };
            assert_eq!((kind_back.as_str(), phase_back.as_str()), (kind, phase));
        }
    }

    #[test]
    fn interactive_move_and_zone_picker_events_round_trip() {
        let event = Event::InteractiveMove {
            window_id: 42,
            output: "eDP-1".to_owned(),
            x: 120.5,
            y: 340.25,
            phase: InteractiveMovePhase::Update,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["InteractiveMove"]["phase"], "update");
        let back: Event = serde_json::from_value(json).unwrap();
        let Event::InteractiveMove {
            window_id,
            output,
            x,
            y,
            phase,
        } = back
        else {
            panic!("wrong variant");
        };
        assert_eq!(
            (window_id, output.as_str(), x, y),
            (42, "eDP-1", 120.5, 340.25)
        );
        assert_eq!(phase, InteractiveMovePhase::Update);

        for (phase, wire) in [
            (InteractiveMovePhase::Begin, "begin"),
            (InteractiveMovePhase::Update, "update"),
            (InteractiveMovePhase::End, "end"),
            (InteractiveMovePhase::Cancel, "cancel"),
        ] {
            let event = Event::InteractiveMove {
                window_id: 42,
                output: "eDP-1".to_owned(),
                x: 1.,
                y: 2.,
                phase,
            };
            let json = serde_json::to_value(&event).unwrap();
            assert_eq!(json["InteractiveMove"]["phase"], wire);
            let back: Event = serde_json::from_value(json).unwrap();
            let Event::InteractiveMove { phase: back, .. } = back else {
                panic!("wrong variant");
            };
            assert_eq!(back, phase);
        }

        let event = Event::SsdZonePickerRequested {
            window_id: 7,
            output: "eDP-1".to_owned(),
            anchor_x: 10.,
            anchor_y: 20.,
            anchor_w: 24.,
            anchor_h: 24.,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["SsdZonePickerRequested"]["anchor_w"], 24.0);
        let back: Event = serde_json::from_value(json).unwrap();
        matches!(back, Event::SsdZonePickerRequested { .. });
    }

    #[test]
    fn old_window_snapshot_defaults_to_not_minimized() {
        let window: Window = serde_json::from_value(window_json()).unwrap();
        assert!(!window.is_minimized);
        assert_eq!(serde_json::to_value(window).unwrap()["is_minimized"], false);
    }

    #[test]
    fn minimization_events_and_reconnected_snapshot_agree() {
        use crate::state::{EventStreamStatePart, WindowsState};

        let visible: Window = serde_json::from_value(window_json()).unwrap();
        let mut minimized = visible.clone();
        minimized.is_minimized = true;
        minimized.is_focused = false;
        minimized.workspace_id = None;
        minimized.layout.pos_in_scrolling_layout = None;
        minimized.layout.tile_pos_in_workspace_view = None;

        let mut live = WindowsState::default();
        live.apply(Event::WindowsChanged {
            windows: vec![visible.clone()],
        });
        for window in [minimized.clone(), minimized, visible] {
            // Cross the JSON wire so the test also covers event serialization.
            let event = Event::WindowOpenedOrChanged {
                window: window.clone(),
            };
            let wire = serde_json::to_vec(&event).unwrap();
            live.apply(serde_json::from_slice(&wire).unwrap());
            assert_eq!(live.windows.len(), 1);
            assert_eq!(
                serde_json::to_value(&live.windows[&42]).unwrap(),
                serde_json::to_value(&window).unwrap()
            );

            let mut reconnected = WindowsState::default();
            for event in live.replicate() {
                reconnected.apply(event);
            }
            assert_eq!(
                serde_json::to_value(&live.windows).unwrap(),
                serde_json::to_value(&reconnected.windows).unwrap()
            );
        }
        live.apply(Event::WindowClosed { id: 42 });
        assert!(live.windows.is_empty());
    }

    #[test]
    fn minimization_request_wire_format() {
        let legacy: Capabilities =
            serde_json::from_value(serde_json::json!({"window_minimization": true})).unwrap();
        assert!(!legacy.window_minimization_animation);
        for (request, wire) in [
            (Request::Capabilities, serde_json::json!("Capabilities")),
            (
                Request::Action(Action::MinimizeWindow { id: None }),
                serde_json::json!({"Action": {"MinimizeWindow": {"id": null}}}),
            ),
            (
                Request::Action(Action::RestoreWindow {
                    id: Some(42),
                    output: Some("DP-1".into()),
                }),
                serde_json::json!({"Action": {"RestoreWindow": {"id": 42, "output": "DP-1"}}}),
            ),
        ] {
            assert_eq!(serde_json::to_value(request).unwrap(), wire);
            let decoded: Request = serde_json::from_value(wire.clone()).unwrap();
            assert_eq!(serde_json::to_value(decoded).unwrap(), wire);
        }
        let response = Response::Capabilities(Capabilities {
            window_minimization: true,
            window_minimization_animation: true,
            window_minimization_effects: vec!["scale".into(), "genie".into()],
            window_lift: false,
            trusted_input_layer: false,
            text_input_geometry: false,
            color_lut: false,
        });
        assert_eq!(
            serde_json::to_value(response).unwrap(),
            serde_json::json!({"Capabilities": {"window_minimization": true, "window_minimization_animation": true, "window_minimization_effects": ["scale", "genie"], "window_lift": false, "trusted_input_layer": false, "text_input_geometry": false, "color_lut": false}})
        );
    }

    #[test]
    fn text_input_geometry_wire_format() {
        let request = Request::SubscribeTextInputGeometry {
            namespace: "test-osk".into(),
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({"SubscribeTextInputGeometry": {"namespace": "test-osk"}})
        );

        let geometry = TextInputGeometryEvent::TextInputGeometry {
            window_id: Some(42),
            rect: Some([10, 20, 0, 16]),
        };
        assert_eq!(
            serde_json::to_value(&geometry).unwrap(),
            serde_json::json!({"TextInputGeometry": {"window_id": 42, "rect": [10, 20, 0, 16]}})
        );
        let clear = TextInputGeometryEvent::TextInputGeometry {
            window_id: None,
            rect: None,
        };
        assert_eq!(
            serde_json::to_value(&clear).unwrap(),
            serde_json::json!({"TextInputGeometry": {"window_id": null, "rect": null}})
        );
        let tap = TextInputGeometryEvent::TextInputTap {
            window_id: 42,
            point: [7, 9],
        };
        assert_eq!(
            serde_json::to_value(&tap).unwrap(),
            serde_json::json!({"TextInputTap": {"window_id": 42, "point": [7, 9]}})
        );
    }

    #[cfg(feature = "clap")]
    #[test]
    fn minimization_cli_arguments() {
        use clap::Parser;

        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            action: Action,
        }

        for (args, expected) in [
            (
                vec!["niri", "minimize-window"],
                serde_json::json!({"MinimizeWindow": {"id": null}}),
            ),
            (
                vec!["niri", "minimize-window", "--id", "42"],
                serde_json::json!({"MinimizeWindow": {"id": 42}}),
            ),
            (
                vec!["niri", "restore-window"],
                serde_json::json!({"RestoreWindow": {"id": null, "output": null}}),
            ),
            (
                vec!["niri", "restore-window", "--id", "42", "--output", "DP-1"],
                serde_json::json!({"RestoreWindow": {"id": 42, "output": "DP-1"}}),
            ),
            (
                vec!["niri", "restore-window", "--output", "DP-1"],
                serde_json::json!({"RestoreWindow": {"id": null, "output": "DP-1"}}),
            ),
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            assert_eq!(serde_json::to_value(cli.action).unwrap(), expected);
        }
        assert!(Cli::try_parse_from(["niri", "minimize-window", "--id", "invalid"]).is_err());
        assert!(Cli::try_parse_from(["niri", "restore-window", "--id", "-1"]).is_err());
    }

    #[test]
    fn scroll_column_actions_round_trip() {
        for (action, variant) in [
            (Action::ScrollColumnLeft {}, "ScrollColumnLeft"),
            (Action::ScrollColumnRight {}, "ScrollColumnRight"),
        ] {
            let json = serde_json::to_value(&action).unwrap();
            assert!(json.get(variant).is_some(), "got {json}");
            let back: Action = serde_json::from_value(json).unwrap();
            assert_eq!(format!("{back:?}"), format!("{action:?}"));
        }
    }

    #[cfg(feature = "clap")]
    #[test]
    fn scroll_column_cli_actions() {
        use clap::Parser;

        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            action: Action,
        }

        for (name, expected) in [
            ("scroll-column-left", "ScrollColumnLeft"),
            ("scroll-column-right", "ScrollColumnRight"),
        ] {
            let cli = Cli::try_parse_from(["niri", name]).unwrap();
            let json = serde_json::to_value(cli.action).unwrap();
            assert!(json.get(expected).is_some(), "got {json}");
        }
    }

    #[test]
    fn parse_size_change() {
        assert_eq!(
            "10".parse::<SizeChange>().unwrap(),
            SizeChange::SetFixed(10),
        );
        assert_eq!(
            "+10".parse::<SizeChange>().unwrap(),
            SizeChange::AdjustFixed(10),
        );
        assert_eq!(
            "-10".parse::<SizeChange>().unwrap(),
            SizeChange::AdjustFixed(-10),
        );
        assert_eq!(
            "10%".parse::<SizeChange>().unwrap(),
            SizeChange::SetProportion(10.),
        );
        assert_eq!(
            "+10%".parse::<SizeChange>().unwrap(),
            SizeChange::AdjustProportion(10.),
        );
        assert_eq!(
            "-10%".parse::<SizeChange>().unwrap(),
            SizeChange::AdjustProportion(-10.),
        );

        assert!("-".parse::<SizeChange>().is_err());
        assert!("10% ".parse::<SizeChange>().is_err());
    }

    fn output_json(hdr_supported: Option<bool>, hdr_active: Option<bool>) -> serde_json::Value {
        let mut json = serde_json::json!({
            "name": "DP-2",
            "make": "AU Optronics",
            "model": "0x97A2",
            "serial": null,
            "physical_size": [380, 210],
            "modes": [{"width": 1920, "height": 1080, "refresh_rate": 60000, "is_preferred": true}],
            "current_mode": 0,
            "is_custom_mode": false,
            "vrr_supported": true,
            "vrr_enabled": false,
            "logical": null,
            "max_bpc": 10
        });
        if let Some(supported) = hdr_supported {
            json["hdr_supported"] = serde_json::json!(supported);
        }
        if let Some(active) = hdr_active {
            json["hdr_active"] = serde_json::json!(active);
        }
        json
    }

    #[test]
    fn output_hdr_fields_round_trip_and_default_to_none() {
        // Outputs from an older compositor don't have the fields at all.
        let legacy: Output = serde_json::from_value(output_json(None, None)).unwrap();
        assert_eq!(legacy.hdr_supported, None);
        assert_eq!(legacy.hdr_active, None);
        // Serializing keeps them explicit so clients can rely on the key existing.
        let wire = serde_json::to_value(&legacy).unwrap();
        assert_eq!(wire["hdr_supported"], serde_json::Value::Null);
        assert_eq!(wire["hdr_active"], serde_json::Value::Null);

        let hdr: Output = serde_json::from_value(output_json(Some(true), Some(true))).unwrap();
        assert_eq!(hdr.hdr_supported, Some(true));
        assert_eq!(hdr.hdr_active, Some(true));
        let round_tripped: Output =
            serde_json::from_value(serde_json::to_value(&hdr).unwrap()).unwrap();
        assert_eq!(round_tripped.hdr_supported, Some(true));
        assert_eq!(round_tripped.hdr_active, Some(true));

        let capable_but_off: Output =
            serde_json::from_value(output_json(Some(true), Some(false))).unwrap();
        assert_eq!(capable_but_off.hdr_active, Some(false));
        let not_capable: Output =
            serde_json::from_value(output_json(Some(false), Some(false))).unwrap();
        assert_eq!(not_capable.hdr_supported, Some(false));
    }

    #[test]
    fn finish_launch_placeholder_action_round_trips() {
        let action = Action::FinishLaunchPlaceholder { id: Some(42) };
        let json = serde_json::to_value(&action).unwrap();
        assert_eq!(json["FinishLaunchPlaceholder"]["id"], 42);
        let back: Action = serde_json::from_value(json).unwrap();
        assert!(
            matches!(back, Action::FinishLaunchPlaceholder { id: Some(42) }),
            "got {back:?}"
        );

        let all = Action::FinishLaunchPlaceholder { id: None };
        let back: Action = serde_json::from_value(serde_json::to_value(&all).unwrap()).unwrap();
        assert!(matches!(back, Action::FinishLaunchPlaceholder { id: None }));
    }

    #[test]
    fn set_native_window_arrangement_action_round_trips() {
        let action = Action::SetNativeWindowArrangement { enabled: false };
        let json = serde_json::to_value(&action).unwrap();
        assert_eq!(json["SetNativeWindowArrangement"]["enabled"], false);
        let back: Action = serde_json::from_value(json).unwrap();
        assert!(matches!(
            back,
            Action::SetNativeWindowArrangement { enabled: false }
        ));
    }

    #[cfg(feature = "clap")]
    #[test]
    fn set_native_window_arrangement_cli() {
        use clap::Parser;

        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            action: Action,
        }

        for (args, enabled) in [
            (
                vec![
                    "niri",
                    "set-native-window-arrangement",
                    "--enabled",
                    "false",
                ],
                false,
            ),
            (
                vec!["niri", "set-native-window-arrangement", "--enabled", "true"],
                true,
            ),
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            assert_eq!(
                serde_json::to_value(&cli.action).unwrap(),
                serde_json::json!({"SetNativeWindowArrangement": {"enabled": enabled}})
            );
        }
        assert!(Cli::try_parse_from(["niri", "set-native-window-arrangement"]).is_err());
    }

    #[test]
    fn output_hdr_capability_fields_round_trip_and_default_to_none() {
        // Older compositors omit every capability field.
        let legacy: Output = serde_json::from_value(output_json(None, None)).unwrap();
        assert_eq!(legacy.hdr_mode, None);
        assert_eq!(legacy.reference_luminance, None);
        assert_eq!(legacy.hdr_max_luminance, None);
        assert_eq!(legacy.hdr_min_luminance, None);
        assert_eq!(legacy.hdr_max_fall, None);

        let mut json = output_json(Some(true), Some(true));
        json["hdr_mode"] = serde_json::json!("on");
        json["reference_luminance"] = serde_json::json!(203.0);
        json["hdr_max_luminance"] = serde_json::json!(1000);
        json["hdr_min_luminance"] = serde_json::json!(5);
        json["hdr_max_fall"] = serde_json::json!(600);

        let output: Output = serde_json::from_value(json).unwrap();
        assert_eq!(output.hdr_mode, Some(HdrMode::On));
        assert_eq!(output.reference_luminance, Some(203.0));
        assert_eq!(output.hdr_max_luminance, Some(1000));
        assert_eq!(output.hdr_min_luminance, Some(5));
        assert_eq!(output.hdr_max_fall, Some(600));

        let wire = serde_json::to_value(&output).unwrap();
        assert_eq!(wire["hdr_mode"], serde_json::json!("on"));
        assert_eq!(wire["reference_luminance"], serde_json::json!(203.0));
        assert_eq!(wire["hdr_max_luminance"], serde_json::json!(1000));
        assert_eq!(wire["hdr_min_luminance"], serde_json::json!(5));
        assert_eq!(wire["hdr_max_fall"], serde_json::json!(600));
    }

    #[test]
    fn parse_position_change() {
        assert_eq!(
            "10".parse::<PositionChange>().unwrap(),
            PositionChange::SetFixed(10.),
        );
        assert_eq!(
            "+10".parse::<PositionChange>().unwrap(),
            PositionChange::AdjustFixed(10.),
        );
        assert_eq!(
            "-10".parse::<PositionChange>().unwrap(),
            PositionChange::AdjustFixed(-10.),
        );

        assert_eq!(
            "10%".parse::<PositionChange>().unwrap(),
            PositionChange::SetProportion(10.)
        );
        assert_eq!(
            "+10%".parse::<PositionChange>().unwrap(),
            PositionChange::AdjustProportion(10.)
        );
        assert_eq!(
            "-10%".parse::<PositionChange>().unwrap(),
            PositionChange::AdjustProportion(-10.)
        );
        assert!("-".parse::<PositionChange>().is_err());
        assert!("10% ".parse::<PositionChange>().is_err());
    }
}
