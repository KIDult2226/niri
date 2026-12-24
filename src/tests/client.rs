use std::cmp::min;
use std::collections::HashMap;
use std::fmt;
use std::fmt::Write as _;
use std::fs::File;
use std::io::Write as _;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use calloop::EventLoop;
use calloop_wayland_source::WaylandSource;
use single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use smithay::reexports::wayland_protocols::wp::color_management::v1::client::wp_color_management_output_v1::{self, WpColorManagementOutputV1};
use smithay::reexports::wayland_protocols::wp::color_management::v1::client::wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1};
use smithay::reexports::wayland_protocols::wp::color_management::v1::client::wp_color_management_surface_v1::WpColorManagementSurfaceV1;
use smithay::reexports::wayland_protocols::wp::color_management::v1::client::wp_color_manager_v1::{
    Primaries, RenderIntent, TransferFunction, WpColorManagerV1,
};
use smithay::reexports::wayland_protocols::wp::color_management::v1::client::wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1;
use smithay::reexports::wayland_protocols::wp::color_management::v1::client::wp_image_description_info_v1::{self, WpImageDescriptionInfoV1};
use smithay::reexports::wayland_protocols::wp::color_management::v1::client::wp_image_description_v1::{self, WpImageDescriptionV1};
use smithay::reexports::wayland_protocols::wp::single_pixel_buffer;
use smithay::reexports::wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1;
use smithay::reexports::wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1};
use smithay::reexports::wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
    zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_manager_v2::ZwpInputMethodManagerV2;
use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::ZwpInputMethodV2;
use smithay::reexports::wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use smithay::reexports::wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ZwpTextInputV3;
use smithay::reexports::wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use smithay::reexports::wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use smithay::reexports::wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use smithay::reexports::wayland_protocols::xdg::shell::client::xdg_popup::{self, XdgPopup};
use smithay::reexports::wayland_protocols::xdg::shell::client::xdg_positioner::XdgPositioner;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::ExtSessionLockV1,
};
use smithay::reexports::wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use smithay::reexports::wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    self, ZwlrLayerShellV1,
};
use smithay::reexports::rustix::fs::{MemfdFlags, memfd_create};
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, ZwlrLayerSurfaceV1,
};
use smithay::reexports::wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1::{self, ZwlrOutputPowerManagerV1},
    zwlr_output_power_v1::{self, ZwlrOutputPowerV1},
};
use smithay::reexports::wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
use smithay::reexports::wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;
use wayland_backend::client::Backend;
use wayland_client::globals::Global;
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_display::WlDisplay;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};

use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::protocol::wl_subsurface::{self, WlSubsurface};
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::protocol::wl_touch::{self, WlTouch};
use wayland_client::{Connection, Dispatch, Proxy as _, QueueHandle};

use crate::protocols::raw::xx_hotkey::v1::client::xx_hotkey_manager_v1::{
    self, XxHotkeyManagerV1,
};
use crate::protocols::raw::xx_hotkey::v1::client::xx_hotkey_v1::{self, XxHotkeyV1};
use crate::utils::id::IdCounter;

pub struct Client {
    pub id: ClientId,
    pub event_loop: EventLoop<'static, State>,
    pub connection: Connection,
    pub qh: QueueHandle<State>,
    pub display: WlDisplay,
    pub state: State,
}

pub struct State {
    pub qh: QueueHandle<State>,

    pub globals: Vec<Global>,
    pub outputs: HashMap<WlOutput, String>,
    pub surfaces: HashMap<WlSurface, Surface>,
    pub seats: HashMap<WlSeat, Seat>,

    pub compositor: Option<WlCompositor>,
    pub subcompositor: Option<WlSubcompositor>,
    pub idle_inhibit_manager: Option<ZwpIdleInhibitManagerV1>,
    pub xdg_wm_base: Option<XdgWmBase>,
    pub layer_shell: Option<ZwlrLayerShellV1>,
    pub virtual_pointer_manager: Option<ZwlrVirtualPointerManagerV1>,
    pub virtual_pointer: Option<ZwlrVirtualPointerV1>,
    pub output_power_manager: Option<ZwlrOutputPowerManagerV1>,
    pub output_powers: Vec<OutputPower>,
    pub foreign_toplevel_manager: Option<ZwlrForeignToplevelManagerV1>,
    pub foreign_toplevels: Vec<ForeignToplevel>,
    pub seat: Option<WlSeat>,
    pub session_lock_manager: Option<ExtSessionLockManagerV1>,
    pub ext_session_lock: Option<ExtSessionLockV1>,
    pub lock_surfaces: Vec<LockSurface>,
    pub popups: Vec<Popup>,
    pub spbm: Option<WpSinglePixelBufferManagerV1>,
    pub shm: Option<WlShm>,
    pub viewporter: Option<WpViewporter>,
    pub color_manager: Option<WpColorManagerV1>,
    pub ksim: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    pub hotkey_manager: Option<XxHotkeyManagerV1>,

    pub hotkey_events: Vec<HotkeyEvent>,
    pub hotkey_events_looked_at: usize,
    pub text_input_manager: Option<ZwpTextInputManagerV3>,
    pub input_method_manager: Option<ZwpInputMethodManagerV2>,
    /// Feedback objects kept alive so preferred_changed events can arrive.
    pub surface_feedbacks: Vec<WpColorManagementSurfaceFeedbackV1>,
    /// Identities received in preferred_changed events, in order.
    pub preferred_changed: Vec<u32>,
    /// Identities received in wp_image_description_v1.ready events, in order.
    pub ready_identities: Vec<u32>,
    /// Named transfer function / primaries from the latest image description info exchange.
    pub info_tf: Option<TransferFunction>,
    pub info_primaries: Option<Primaries>,
    /// Last received luminances info event as (min ×10000, max, reference white).
    pub info_luminances: Option<(u32, u32, u32)>,
    /// Last received target_luminance info event as (min ×10000, max).
    pub info_target_luminance: Option<(u32, u32)>,

    pub windows: Vec<Window>,
    pub layers: Vec<LayerSurface>,
}

pub struct Window {
    pub qh: QueueHandle<State>,
    pub spbm: WpSinglePixelBufferManagerV1,

    pub surface: WlSurface,
    pub xdg_surface: XdgSurface,
    pub xdg_toplevel: XdgToplevel,
    pub viewport: WpViewport,
    pub pending_configure: Configure,
    pub configures_received: Vec<(u32, Configure)>,
    pub close_requested: bool,
    pub wm_capabilities: Vec<xdg_toplevel::WmCapabilities>,

    pub configures_looked_at: usize,
}

pub struct Popup {
    pub surface: WlSurface,
    pub xdg_surface: XdgSurface,
    pub popup: XdgPopup,
    pub done: bool,
}

pub struct OutputPower {
    pub control: ZwlrOutputPowerV1,
    pub modes: Vec<bool>,
    pub failed: bool,
}

pub struct ForeignToplevel {
    pub handle: ZwlrForeignToplevelHandleV1,
    pub title: String,
    pub app_id: String,
    pub states: Vec<zwlr_foreign_toplevel_handle_v1::State>,
    pub closed: bool,
}

pub struct LayerSurface {
    pub qh: QueueHandle<State>,
    pub spbm: WpSinglePixelBufferManagerV1,

    pub surface: WlSurface,
    pub layer_surface: ZwlrLayerSurfaceV1,
    pub viewport: WpViewport,
    pub configures_received: Vec<(u32, LayerConfigure)>,
    pub close_requested: bool,

    pub configures_looked_at: usize,
}

pub struct LockSurface {
    pub qh: QueueHandle<State>,
    pub spbm: WpSinglePixelBufferManagerV1,

    pub surface: WlSurface,
    pub lock_surface: ExtSessionLockSurfaceV1,
    pub viewport: WpViewport,
    pub configures_received: Vec<(u32, (u32, u32))>,
}

#[derive(Debug, Default)]
pub struct Seat {
    pub keyboard: Option<Keyboard>,
    pub touch: Option<Touch>,
}

#[derive(Debug)]
pub struct Surface {
    pub keyboard_events_received: Vec<KeyboardEvent>,
    pub keyboard_events_looked_at: usize,
    pub touch_events_received: Vec<TouchEvent>,
    pub touch_events_looked_at: usize,
}

#[derive(Debug)]
pub struct Keyboard {
    pub proxy: WlKeyboard,
    pub surface: Option<WlSurface>,
}

#[derive(Debug)]
pub struct Touch {
    pub proxy: WlTouch,
    pub surface: Option<WlSurface>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TouchEvent {
    Down { id: i32, position: (f64, f64) },
    Motion { id: i32, position: (f64, f64) },
    Up { id: i32 },
    Cancel,
    Frame,
}

#[derive(Debug)]
pub enum KeyboardEvent {
    Enter {
        keys: Vec<u32>,
    },
    Leave,
    Key {
        key: u32,
        state: wl_keyboard::KeyState,
    },
    Modifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
}

#[derive(Debug)]
pub enum HotkeyEvent {
    Bound,
    Denied(String),
    Revoked(String),
    Triggered,
    Released,
}

#[derive(Debug, Clone, Default)]
pub struct Configure {
    pub size: (i32, i32),
    pub bounds: Option<(i32, i32)>,
    pub states: Vec<xdg_toplevel::State>,
}

#[derive(Debug, Clone, Copy)]
pub struct LayerConfigure {
    pub size: (u32, u32),
}

#[derive(Clone, Copy, Default)]
pub struct LayerMargin {
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

#[derive(Clone, Copy, Default)]
pub struct LayerConfigureProps {
    pub size: Option<(u32, u32)>,
    pub anchor: Option<zwlr_layer_surface_v1::Anchor>,
    pub exclusive_zone: Option<i32>,
    pub margin: Option<LayerMargin>,
    pub kb_interactivity: Option<zwlr_layer_surface_v1::KeyboardInteractivity>,
    pub layer: Option<zwlr_layer_shell_v1::Layer>,
    pub exclusive_edge: Option<zwlr_layer_surface_v1::Anchor>,
}

#[derive(Default)]
pub struct SyncData {
    pub done: AtomicBool,
}

static CLIENT_ID_COUNTER: IdCounter = IdCounter::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClientId(u64);

impl ClientId {
    fn next() -> ClientId {
        ClientId(CLIENT_ID_COUNTER.next())
    }
}

impl fmt::Display for HotkeyEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HotkeyEvent::Bound => write!(f, "bound"),
            HotkeyEvent::Denied(message) => write!(f, "denied: {message}"),
            HotkeyEvent::Revoked(message) => write!(f, "revoked: {message}"),
            HotkeyEvent::Triggered => write!(f, "triggered"),
            HotkeyEvent::Released => write!(f, "released"),
        }
    }
}

impl fmt::Display for KeyboardEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyboardEvent::Enter { keys } => {
                write!(f, "enter: {keys:?}")?;
            }
            KeyboardEvent::Leave => {
                write!(f, "leave")?;
            }
            KeyboardEvent::Key { key, state } => {
                let action = match state {
                    wl_keyboard::KeyState::Released => "released",
                    wl_keyboard::KeyState::Pressed => "pressed",
                    wl_keyboard::KeyState::Repeated => "repeated",
                    _ => unreachable!(),
                };
                write!(f, "key {action}: {key}")?;
            }
            KeyboardEvent::Modifiers {
                depressed,
                latched,
                locked,
                group,
            } => {
                write!(
                    f,
                    "modifiers: depressed={depressed}, latched={latched}, \
                     locked={locked}, group={group}"
                )?;
            }
        }
        Ok(())
    }
}

impl fmt::Display for Configure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "size: {} × {}, ", self.size.0, self.size.1)?;
        if let Some(bounds) = self.bounds {
            write!(f, "bounds: {} × {}, ", bounds.0, bounds.1)?;
        } else {
            write!(f, "bounds: none, ")?;
        }
        write!(f, "states: {:?}", self.states)?;
        Ok(())
    }
}

impl fmt::Display for LayerConfigure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "size: {} × {}", self.size.0, self.size.1)?;
        Ok(())
    }
}

impl Client {
    pub fn new(stream: UnixStream) -> Self {
        let id = ClientId::next();

        let event_loop = EventLoop::try_new().unwrap();
        let backend = Backend::connect(stream).unwrap();
        let connection = Connection::from_backend(backend);
        let queue = connection.new_event_queue();
        let qh = queue.handle();
        WaylandSource::new(connection.clone(), queue)
            .insert(event_loop.handle())
            .unwrap();

        let display = connection.display();
        let _registry = display.get_registry(&qh, ());
        connection.flush().unwrap();

        let state = State {
            qh: qh.clone(),
            globals: Vec::new(),
            outputs: HashMap::new(),
            surfaces: HashMap::new(),
            seats: HashMap::new(),
            compositor: None,
            subcompositor: None,
            idle_inhibit_manager: None,
            xdg_wm_base: None,
            layer_shell: None,
            virtual_pointer_manager: None,
            virtual_pointer: None,
            output_power_manager: None,
            output_powers: Vec::new(),
            foreign_toplevel_manager: None,
            foreign_toplevels: Vec::new(),
            seat: None,
            session_lock_manager: None,
            ext_session_lock: None,
            lock_surfaces: Vec::new(),
            popups: Vec::new(),
            spbm: None,
            shm: None,
            viewporter: None,
            color_manager: None,
            ksim: None,
            hotkey_manager: None,
            hotkey_events: Vec::new(),
            hotkey_events_looked_at: 0,
            text_input_manager: None,
            input_method_manager: None,
            surface_feedbacks: Vec::new(),
            preferred_changed: Vec::new(),
            ready_identities: Vec::new(),
            info_tf: None,
            info_primaries: None,
            info_luminances: None,
            info_target_luminance: None,
            windows: Vec::new(),
            layers: Vec::new(),
        };

        Self {
            id,
            event_loop,
            connection,
            qh,
            display,
            state,
        }
    }

    pub fn dispatch(&mut self) {
        self.event_loop
            .dispatch(Duration::ZERO, &mut self.state)
            .unwrap();

        if let Some(error) = self.connection.protocol_error() {
            panic!("{error}");
        }
    }

    pub fn send_sync(&self) -> Arc<SyncData> {
        let data = Arc::new(SyncData::default());
        self.display.sync(&self.qh, data.clone());
        self.connection.flush().unwrap();
        data
    }

    pub fn create_input_method(&mut self) -> ZwpInputMethodV2 {
        let manager = self
            .state
            .input_method_manager
            .clone()
            .expect("input method manager not bound");
        let seat = self.state.seat.clone().expect("seat not bound");
        manager.get_input_method(&seat, &self.qh, ())
    }

    pub fn create_text_input(&mut self) -> ZwpTextInputV3 {
        let manager = self
            .state
            .text_input_manager
            .clone()
            .expect("text input manager not bound");
        let seat = self.state.seat.clone().expect("seat not bound");
        manager.get_text_input(&seat, &self.qh, ())
    }

    pub fn create_window(&mut self) -> &mut Window {
        self.state.create_window()
    }

    pub fn window(&mut self, surface: &WlSurface) -> &mut Window {
        self.state.window(surface)
    }

    /// Drives the color-management requests `wayland-info` sends: bind an output's image
    /// description and query its information.
    pub fn probe_output_color_management(&mut self) {
        let manager = self.state.color_manager.clone().expect("manager not bound");
        let output = self.state.outputs.keys().next().expect("no output").clone();

        let output_cm = manager.get_output(&output, &self.qh, ());
        let image = output_cm.get_image_description(&self.qh, ());
        let _info = image.get_information(&self.qh, ());
        self.connection.flush().unwrap();
    }

    /// Creates a subsurface of `parent` with a buffer attached and committed, like winewayland does
    /// for Vulkan swapchain presentation. Returns the subsurface's wl_surface.
    pub fn create_committed_subsurface(&mut self, parent: &WlSurface) -> WlSurface {
        self.create_positioned_subsurface(parent, 0, 0)
    }

    /// Creates a committed subsurface of `parent` at a parent-surface-relative position.
    pub fn create_positioned_subsurface(
        &mut self,
        parent: &WlSurface,
        x: i32,
        y: i32,
    ) -> WlSurface {
        let compositor = self.state.compositor.as_ref().unwrap();
        let subcompositor = self
            .state
            .subcompositor
            .as_ref()
            .expect("no wl_subcompositor");
        let spbm = self.state.spbm.as_ref().unwrap();

        let surface = compositor.create_surface(&self.qh, ());
        let subsurface = subcompositor.get_subsurface(&surface, parent, &self.qh, ());
        subsurface.set_position(x, y);
        let buffer = spbm.create_u32_rgba_buffer(0, 0, 0, u32::MAX, &self.qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        parent.commit();
        self.connection.flush().unwrap();
        surface
    }

    /// Drives the color-management requests an HDR-aware client (SDL3) sends at startup: create a
    /// surface feedback object and query the preferred image description and its information. The
    /// feedback object is kept alive so later preferred_changed events arrive.
    pub fn probe_surface_preferred(&mut self, surface: &WlSurface) {
        let manager = self.state.color_manager.clone().expect("manager not bound");
        let feedback = manager.get_surface_feedback(surface, &self.qh, ());
        let image = feedback.get_preferred(&self.qh, ());
        let _info = image.get_information(&self.qh, ());
        self.state.surface_feedbacks.push(feedback);
        self.connection.flush().unwrap();
    }

    /// Re-queries the preferred description (without creating a new feedback object) and its info.
    pub fn requery_preferred(&mut self) {
        let feedback = self
            .state
            .surface_feedbacks
            .last()
            .expect("no feedback object");
        let image = feedback.get_preferred(&self.qh, ());
        let _info = image.get_information(&self.qh, ());
        self.connection.flush().unwrap();
    }

    /// Drives the color-management requests an HDR client (mpv gpu-next) sends: build a parametric
    /// image description and attach it to a surface.
    pub fn create_and_attach_hdr_description(
        &mut self,
        surface: &WlSurface,
        tf: TransferFunction,
        primaries: Primaries,
        intent: RenderIntent,
    ) {
        let manager = self.state.color_manager.clone().expect("manager not bound");

        let creator = manager.create_parametric_creator(&self.qh, ());
        creator.set_tf_named(tf);
        creator.set_primaries_named(primaries);
        // min L = 0.005 cd/m² (×10000), max L = 1000 cd/m².
        creator.set_mastering_luminance(50, 1000);
        creator.set_max_cll(1000);
        creator.set_max_fall(400);
        let image = creator.create(&self.qh, ());

        let cm_surface = manager.get_surface(surface, &self.qh, ());
        cm_surface.set_image_description(&image, intent);
        self.connection.flush().unwrap();
    }

    /// Like [`create_and_attach_hdr_description`](Self::create_and_attach_hdr_description), but
    /// additionally sets BT.2020 mastering display primaries — a target color volume that
    /// requires the `extended_target_volume` feature whenever it exceeds the container
    /// primaries.
    pub fn create_and_attach_hdr_description_with_target_volume(
        &mut self,
        surface: &WlSurface,
        tf: TransferFunction,
        primaries: Primaries,
        intent: RenderIntent,
    ) {
        let manager = self.state.color_manager.clone().expect("manager not bound");

        let creator = manager.create_parametric_creator(&self.qh, ());
        creator.set_tf_named(tf);
        creator.set_primaries_named(primaries);
        // BT.2020 primaries and D65 white point, in protocol wire units (xy * 1e6).
        creator.set_mastering_display_primaries(
            708_000, 292_000, 170_000, 797_000, 131_000, 46_000, 312_700, 329_000,
        );
        creator.set_mastering_luminance(50, 1000);
        let image = creator.create(&self.qh, ());

        let cm_surface = manager.get_surface(surface, &self.qh, ());
        cm_surface.set_image_description(&image, intent);
        self.connection.flush().unwrap();
    }

    /// Builds a parametric image description using raw chromaticity coordinates
    /// (`set_primaries`) instead of a named set, and attaches it to a surface.
    pub fn create_and_attach_custom_primaries_description(
        &mut self,
        surface: &WlSurface,
        tf: TransferFunction,
        primaries: [(i32, i32); 4],
        intent: RenderIntent,
    ) {
        let manager = self.state.color_manager.clone().expect("manager not bound");

        let creator = manager.create_parametric_creator(&self.qh, ());
        creator.set_tf_named(tf);
        let [r, g, b, w] = primaries;
        creator.set_primaries(r.0, r.1, g.0, g.1, b.0, b.1, w.0, w.1);
        let image = creator.create(&self.qh, ());

        let cm_surface = manager.get_surface(surface, &self.qh, ());
        cm_surface.set_image_description(&image, intent);
        self.connection.flush().unwrap();
    }

    /// Drives the requests a Windows-scRGB client (winewayland in scRGB mode) sends: create the
    /// pre-defined scRGB image description and attach it to a surface.
    pub fn create_and_attach_scrgb_description(&mut self, surface: &WlSurface) {
        let manager = self.state.color_manager.clone().expect("manager not bound");

        let image = manager.create_windows_scrgb(&self.qh, ());
        let cm_surface = manager.get_surface(surface, &self.qh, ());
        cm_surface.set_image_description(&image, RenderIntent::Perceptual);
        self.connection.flush().unwrap();
    }

    /// Drives the requests winewayland sends for HDR10 (VK_COLOR_SPACE_HDR10_ST2084_EXT)
    /// swapchains: create the pre-defined Windows-BT.2100 image description (v3) and attach it
    /// to a surface.
    pub fn create_and_attach_bt2100_description(&mut self, surface: &WlSurface) {
        let manager = self.state.color_manager.clone().expect("manager not bound");

        let image = manager.create_windows_bt2100(&self.qh, ());
        let cm_surface = manager.get_surface(surface, &self.qh, ());
        cm_surface.set_image_description(&image, RenderIntent::Perceptual);
        self.connection.flush().unwrap();
    }

    pub fn create_layer(
        &mut self,
        output: Option<&WlOutput>,
        layer: zwlr_layer_shell_v1::Layer,
        namespace: &str,
    ) -> &mut LayerSurface {
        self.state.create_layer(output, layer, namespace.to_owned())
    }

    pub fn layer(&mut self, surface: &WlSurface) -> &mut LayerSurface {
        self.state.layer(surface)
    }

    pub fn request_lock(&mut self) {
        self.state.request_lock();
    }

    pub fn create_lock_surface(&mut self, output: &WlOutput) -> &mut LockSurface {
        self.state.create_lock_surface(output)
    }

    pub fn lock_surface(&mut self, surface: &WlSurface) -> &mut LockSurface {
        self.state.lock_surface(surface)
    }

    pub fn unlock_session(&mut self) {
        self.state.unlock_session();
    }

    pub fn output(&mut self, name: &str) -> WlOutput {
        self.state
            .outputs
            .iter()
            .find(|(_, v)| *v == name)
            .unwrap()
            .0
            .clone()
    }

    pub fn get_output_power(&mut self, output: &WlOutput) -> &mut OutputPower {
        let manager = self
            .state
            .output_power_manager
            .as_ref()
            .expect("output power manager not bound")
            .clone();
        let control = manager.get_output_power(output, &self.state.qh, output.clone());
        self.state.output_powers.push(OutputPower {
            control,
            modes: Vec::new(),
            failed: false,
        });
        self.state.output_powers.last_mut().unwrap()
    }
}

impl State {
    pub fn create_surface(&mut self) -> WlSurface {
        let compositor = self.compositor.as_ref().unwrap();
        let surface = compositor.create_surface(&self.qh, ());
        self.surfaces.insert(
            surface.clone(),
            Surface {
                keyboard_events_received: Vec::new(),
                keyboard_events_looked_at: 0,
                touch_events_received: Vec::new(),
                touch_events_looked_at: 0,
            },
        );
        surface
    }

    pub fn create_window(&mut self) -> &mut Window {
        let surface = self.create_surface();

        let xdg_wm_base = self.xdg_wm_base.as_ref().unwrap();
        let viewporter = self.viewporter.as_ref().unwrap();

        let xdg_surface = xdg_wm_base.get_xdg_surface(&surface, &self.qh, ());
        let xdg_toplevel = xdg_surface.get_toplevel(&self.qh, ());
        let viewport = viewporter.get_viewport(&surface, &self.qh, ());

        let window = Window {
            qh: self.qh.clone(),
            spbm: self.spbm.clone().unwrap(),

            surface,
            xdg_surface,
            xdg_toplevel,
            viewport,
            pending_configure: Configure::default(),
            configures_received: Vec::new(),
            close_requested: false,
            wm_capabilities: Vec::new(),

            configures_looked_at: 0,
        };

        self.windows.push(window);
        self.windows.last_mut().unwrap()
    }

    pub fn window(&mut self, surface: &WlSurface) -> &mut Window {
        self.windows
            .iter_mut()
            .find(|w| w.surface == *surface)
            .unwrap()
    }

    pub fn create_layer(
        &mut self,
        output: Option<&WlOutput>,
        layer: zwlr_layer_shell_v1::Layer,
        namespace: String,
    ) -> &mut LayerSurface {
        let surface = self.create_surface();

        let layer_shell = self.layer_shell.as_ref().unwrap();
        let viewporter = self.viewporter.as_ref().unwrap();

        let layer_surface =
            layer_shell.get_layer_surface(&surface, output, layer, namespace, &self.qh, ());
        let viewport = viewporter.get_viewport(&surface, &self.qh, ());

        let layer_surface = LayerSurface {
            qh: self.qh.clone(),
            spbm: self.spbm.clone().unwrap(),

            surface,
            layer_surface,
            viewport,
            configures_received: Vec::new(),
            close_requested: false,

            configures_looked_at: 0,
        };

        self.layers.push(layer_surface);
        self.layers.last_mut().unwrap()
    }

    pub fn layer(&mut self, surface: &WlSurface) -> &mut LayerSurface {
        self.layers
            .iter_mut()
            .find(|w| w.surface == *surface)
            .unwrap()
    }

    pub fn request_lock(&mut self) {
        let manager = self.session_lock_manager.as_ref().unwrap();
        let lock = manager.lock(&self.qh, ());
        self.ext_session_lock = Some(lock);
    }

    pub fn create_lock_surface(&mut self, output: &WlOutput) -> &mut LockSurface {
        if self.ext_session_lock.is_none() {
            self.request_lock();
        }
        let surface = self.create_surface();
        let lock_surface = self.ext_session_lock.as_ref().unwrap().get_lock_surface(
            &surface,
            output,
            &self.qh,
            (),
        );
        let viewport = self
            .viewporter
            .as_ref()
            .unwrap()
            .get_viewport(&surface, &self.qh, ());

        self.lock_surfaces.push(LockSurface {
            qh: self.qh.clone(),
            spbm: self.spbm.clone().unwrap(),

            surface,
            lock_surface,
            viewport,
            configures_received: Vec::new(),
        });
        self.lock_surfaces.last_mut().unwrap()
    }

    pub fn lock_surface(&mut self, surface: &WlSurface) -> &mut LockSurface {
        self.lock_surfaces
            .iter_mut()
            .find(|lock_surface| lock_surface.surface == *surface)
            .unwrap()
    }

    pub fn unlock_session(&mut self) {
        if let Some(lock) = self.ext_session_lock.as_ref() {
            lock.unlock_and_destroy();
        }
    }

    pub fn recent_keyboard_events(
        &mut self,
        surface: &WlSurface,
    ) -> impl Iterator<Item = &KeyboardEvent> + '_ {
        let surface = self.surfaces.get_mut(surface).unwrap();
        surface.recent_keyboard_events()
    }

    pub fn format_recent_keyboard_events(&mut self, surface: &WlSurface) -> String {
        let surface = self.surfaces.get_mut(surface).unwrap();
        surface.format_recent_keyboard_events()
    }

    pub fn inhibit_shortcuts(&self, surface: &WlSurface) -> ZwpKeyboardShortcutsInhibitorV1 {
        let ksim = self.ksim.as_ref().unwrap();
        let seat = self.seats.keys().next().unwrap();
        ksim.inhibit_shortcuts(surface, seat, &self.qh, ())
    }

    pub fn bind_key_hotkey(
        &self,
        keysym: u32,
        modifiers: xx_hotkey_manager_v1::Modifiers,
    ) -> XxHotkeyV1 {
        let manager = self.hotkey_manager.as_ref().unwrap();
        let hotkey = manager.create_hotkey(&self.qh, ());
        hotkey.set_key_trigger(keysym, modifiers);
        hotkey.commit();
        hotkey
    }

    pub fn bind_button_hotkey(
        &self,
        button: u32,
        modifiers: xx_hotkey_manager_v1::Modifiers,
    ) -> XxHotkeyV1 {
        let manager = self.hotkey_manager.as_ref().unwrap();
        let hotkey = manager.create_hotkey(&self.qh, ());
        hotkey.set_button_trigger(button, modifiers);
        hotkey.commit();
        hotkey
    }

    pub fn recent_hotkey_events(&mut self) -> impl Iterator<Item = &HotkeyEvent> {
        let start = self.hotkey_events_looked_at;
        self.hotkey_events_looked_at = self.hotkey_events.len();
        self.hotkey_events[start..].iter()
    }

    pub fn virtual_pointer(&mut self) -> ZwlrVirtualPointerV1 {
        if let Some(pointer) = &self.virtual_pointer {
            return pointer.clone();
        }

        let manager = self.virtual_pointer_manager.as_ref().unwrap();
        let pointer = manager.create_virtual_pointer(None, &self.qh, ());
        self.virtual_pointer = Some(pointer.clone());
        pointer
    }
}

impl Window {
    pub fn commit(&self) {
        self.surface.commit();
    }

    pub fn ack_last(&self) {
        let serial = self.configures_received.last().unwrap().0;
        self.xdg_surface.ack_configure(serial);
    }

    pub fn ack_last_and_commit(&self) {
        self.ack_last();
        self.commit();
    }

    pub fn attach_new_buffer(&self) {
        let buffer = self.spbm.create_u32_rgba_buffer(0, 0, 0, 0, &self.qh, ());
        self.surface.attach(Some(&buffer), 0, 0);
    }

    pub fn attach_null(&self) {
        self.surface.attach(None, 0, 0);
    }

    pub fn set_size(&self, w: u16, h: u16) {
        self.viewport.set_destination(i32::from(w), i32::from(h));
    }

    pub fn set_fullscreen(&self, output: Option<&WlOutput>) {
        self.xdg_toplevel.set_fullscreen(output);
    }

    pub fn unset_fullscreen(&self) {
        self.xdg_toplevel.unset_fullscreen();
    }

    pub fn set_maximized(&self) {
        self.xdg_toplevel.set_maximized();
    }

    pub fn unset_maximized(&self) {
        self.xdg_toplevel.unset_maximized();
    }

    pub fn set_parent(&self, parent: Option<&XdgToplevel>) {
        self.xdg_toplevel.set_parent(parent);
    }

    pub fn set_title(&self, title: &str) {
        self.xdg_toplevel.set_title(title.to_owned());
    }

    pub fn recent_configures(&mut self) -> impl Iterator<Item = &Configure> {
        let start = self.configures_looked_at;
        self.configures_looked_at = self.configures_received.len();
        self.configures_received[start..].iter().map(|(_, c)| c)
    }

    pub fn format_recent_configures(&mut self) -> String {
        let mut buf = String::new();
        for configure in self.recent_configures() {
            if !buf.is_empty() {
                buf.push('\n');
            }
            write!(buf, "{configure}").unwrap();
        }
        buf
    }
}

impl LayerSurface {
    pub fn commit(&self) {
        self.surface.commit();
    }

    pub fn ack_last(&self) {
        let serial = self.configures_received.last().unwrap().0;
        self.layer_surface.ack_configure(serial);
    }

    pub fn ack_last_and_commit(&self) {
        self.ack_last();
        self.commit();
    }

    pub fn set_configure_props(&self, props: LayerConfigureProps) {
        let LayerConfigureProps {
            size,
            anchor,
            exclusive_zone,
            margin,
            kb_interactivity,
            layer,
            exclusive_edge,
        } = props;

        if let Some(x) = size {
            self.layer_surface.set_size(x.0, x.1);
        }
        if let Some(x) = anchor {
            self.layer_surface.set_anchor(x);
        }
        if let Some(x) = exclusive_zone {
            self.layer_surface.set_exclusive_zone(x);
        }
        if let Some(x) = margin {
            self.layer_surface
                .set_margin(x.top, x.right, x.bottom, x.left);
        }
        if let Some(x) = kb_interactivity {
            self.layer_surface.set_keyboard_interactivity(x);
        }
        if let Some(x) = layer {
            self.layer_surface.set_layer(x);
        }
        if let Some(x) = exclusive_edge {
            self.layer_surface.set_exclusive_edge(x);
        }
    }

    pub fn attach_new_buffer(&self) {
        let buffer = self.spbm.create_u32_rgba_buffer(0, 0, 0, 0, &self.qh, ());
        self.surface.attach(Some(&buffer), 0, 0);
    }

    pub fn attach_null(&self) {
        self.surface.attach(None, 0, 0);
    }

    pub fn set_size(&self, w: u16, h: u16) {
        self.viewport.set_destination(i32::from(w), i32::from(h));
    }

    pub fn recent_configures(&mut self) -> impl Iterator<Item = &LayerConfigure> {
        let start = self.configures_looked_at;
        self.configures_looked_at = self.configures_received.len();
        self.configures_received[start..].iter().map(|(_, c)| c)
    }

    pub fn format_recent_configures(&mut self) -> String {
        let mut buf = String::new();
        for configure in self.recent_configures() {
            if !buf.is_empty() {
                buf.push('\n');
            }
            write!(buf, "{configure}").unwrap();
        }
        buf
    }
}

impl Surface {
    pub fn recent_keyboard_events(&mut self) -> impl Iterator<Item = &KeyboardEvent> {
        let start = self.keyboard_events_looked_at;
        self.keyboard_events_looked_at = self.keyboard_events_received.len();
        self.keyboard_events_received[start..].iter()
    }

    pub fn format_recent_keyboard_events(&mut self) -> String {
        let mut buf = String::new();
        for event in self.recent_keyboard_events() {
            if !buf.is_empty() {
                buf.push('\n');
            }
            write!(buf, "{event}").unwrap();
        }
        buf
    }
}

impl LockSurface {
    pub fn commit(&self) {
        self.surface.commit();
    }

    pub fn ack_last(&self) {
        let serial = self.configures_received.last().unwrap().0;
        self.lock_surface.ack_configure(serial);
    }

    pub fn attach_color(&self, r: u32, g: u32, b: u32, a: u32) {
        let buffer = self.spbm.create_u32_rgba_buffer(r, g, b, a, &self.qh, ());
        self.surface.attach(Some(&buffer), 0, 0);
    }

    /// Attach four solid quadrants (TL, TR, BL, BR) so rotation and scaling are visible.
    pub fn attach_pattern(
        &self,
        shm: &WlShm,
        width: u32,
        height: u32,
        quadrants: [(u8, u8, u8); 4],
    ) {
        let len = width * height * 4;
        let file = File::from(memfd_create("niri-lock-pattern", MemfdFlags::CLOEXEC).unwrap());
        file.set_len(u64::from(len)).unwrap();
        let mut data = Vec::with_capacity(len as usize);
        for y in 0..height {
            for x in 0..width {
                let quadrant = usize::from(x >= width / 2) + 2 * usize::from(y >= height / 2);
                let (r, g, b) = quadrants[quadrant];
                data.extend_from_slice(&[b, g, r, 255]);
            }
        }
        let mut file = file;
        file.write_all(&data).unwrap();
        let pool = shm.create_pool(file.as_fd(), len as i32, &self.qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            (width * 4) as i32,
            wl_shm::Format::Argb8888,
            &self.qh,
            (),
        );
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface
            .damage_buffer(0, 0, width as i32, height as i32);
        self.viewport.set_destination(width as i32, height as i32);
        self.surface.commit();
    }

    pub fn fit_last_configure(&self) {
        let (_, (width, height)) = *self.configures_received.last().unwrap();
        self.viewport.set_destination(width as i32, height as i32);
    }
}

impl Dispatch<WlCallback, Arc<SyncData>> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WlCallback,
        event: <WlCallback as wayland_client::Proxy>::Event,
        data: &Arc<SyncData>,
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            wl_callback::Event::Done { .. } => data.done.store(true, Ordering::Relaxed),
            _ => unreachable!(),
        }
    }
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: <WlRegistry as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                if interface == WlCompositor::interface().name {
                    let version = min(version, WlCompositor::interface().version);
                    state.compositor = Some(registry.bind(name, version, qh, ()));
                } else if interface == ZwpIdleInhibitManagerV1::interface().name {
                    state.idle_inhibit_manager = Some(registry.bind(name, 1, qh, ()));
                } else if interface == XdgWmBase::interface().name {
                    let version = min(version, XdgWmBase::interface().version);
                    state.xdg_wm_base = Some(registry.bind(name, version, qh, ()));
                } else if interface == ZwlrLayerShellV1::interface().name {
                    let version = min(version, ZwlrLayerShellV1::interface().version);
                    state.layer_shell = Some(registry.bind(name, version, qh, ()));
                } else if interface == WpSinglePixelBufferManagerV1::interface().name {
                    let version = min(version, WpSinglePixelBufferManagerV1::interface().version);
                    state.spbm = Some(registry.bind(name, version, qh, ()));
                } else if interface == WlShm::interface().name {
                    let version = min(version, 1);
                    state.shm = Some(registry.bind(name, version, qh, ()));
                } else if interface == WpViewporter::interface().name {
                    let version = min(version, WpViewporter::interface().version);
                    state.viewporter = Some(registry.bind(name, version, qh, ()));
                } else if interface == WlSubcompositor::interface().name {
                    let version = min(version, WlSubcompositor::interface().version);
                    state.subcompositor = Some(registry.bind(name, version, qh, ()));
                } else if interface == ZwlrForeignToplevelManagerV1::interface().name {
                    state.foreign_toplevel_manager =
                        Some(registry.bind(name, min(version, 3), qh, ()));
                } else if interface == ExtSessionLockManagerV1::interface().name {
                    state.session_lock_manager = Some(registry.bind(name, 1, qh, ()));
                } else if interface == ZwlrVirtualPointerManagerV1::interface().name {
                    let version = min(version, ZwlrVirtualPointerManagerV1::interface().version);
                    state.virtual_pointer_manager = Some(registry.bind(name, version, qh, ()));
                } else if interface == ZwlrOutputPowerManagerV1::interface().name {
                    let version = min(version, ZwlrOutputPowerManagerV1::interface().version);
                    state.output_power_manager = Some(registry.bind(name, version, qh, ()));
                } else if interface == WpColorManagerV1::interface().name {
                    let version = min(version, WpColorManagerV1::interface().version);
                    state.color_manager = Some(registry.bind(name, version, qh, ()));
                } else if interface == WlOutput::interface().name {
                    let version = min(version, WlOutput::interface().version);
                    let output = registry.bind(name, version, qh, ());
                    state.outputs.insert(output, String::new());
                } else if interface == WlSeat::interface().name {
                    let version = min(version, WlSeat::interface().version);
                    let seat: WlSeat = registry.bind(name, version, qh, ());
                    state.seat = Some(seat.clone());
                    state.seats.insert(seat, Seat::default());
                } else if interface == ZwpInputMethodManagerV2::interface().name {
                    let version = min(version, ZwpInputMethodManagerV2::interface().version);
                    state.input_method_manager = Some(registry.bind(name, version, qh, ()));
                } else if interface == ZwpTextInputManagerV3::interface().name {
                    let version = min(version, ZwpTextInputManagerV3::interface().version);
                    state.text_input_manager = Some(registry.bind(name, version, qh, ()));
                } else if interface == ZwpKeyboardShortcutsInhibitManagerV1::interface().name {
                    let version = min(
                        version,
                        ZwpKeyboardShortcutsInhibitManagerV1::interface().version,
                    );
                    state.ksim = Some(registry.bind(name, version, qh, ()));
                } else if interface == XxHotkeyManagerV1::interface().name {
                    let version = min(version, XxHotkeyManagerV1::interface().version);
                    state.hotkey_manager = Some(registry.bind(name, version, qh, ()));
                }

                let global = Global {
                    name,
                    interface,
                    version,
                };
                state.globals.push(global);
            }
            wl_registry::Event::GlobalRemove { .. } => (),
            _ => unreachable!(),
        }
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        output: &WlOutput,
        event: <WlOutput as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Geometry { .. } => (),
            wl_output::Event::Mode { .. } => (),
            wl_output::Event::Done => (),
            wl_output::Event::Scale { .. } => (),
            wl_output::Event::Name { name } => {
                *state.outputs.get_mut(output).unwrap() = name;
            }
            wl_output::Event::Description { .. } => (),
            _ => unreachable!(),
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: <WlSeat as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_seat::Event::Capabilities { capabilities } => {
                let capabilities = capabilities.into_result().unwrap();
                let data = state.seats.get_mut(seat).unwrap();

                if capabilities.contains(wl_seat::Capability::Keyboard) {
                    if data.keyboard.is_none() {
                        let keyboard = Keyboard {
                            proxy: seat.get_keyboard(qh, seat.clone()),
                            surface: None,
                        };
                        data.keyboard = Some(keyboard);
                    }
                } else {
                    if let Some(keyboard) = data.keyboard.take() {
                        keyboard.proxy.release();
                    }
                }

                if capabilities.contains(wl_seat::Capability::Touch) {
                    if data.touch.is_none() {
                        let touch = Touch {
                            proxy: seat.get_touch(qh, seat.clone()),
                            surface: None,
                        };
                        data.touch = Some(touch);
                    }
                } else {
                    if let Some(touch) = data.touch.take() {
                        touch.proxy.release();
                    }
                }
            }
            wl_seat::Event::Name { .. } => (),
            _ => unreachable!(),
        }
    }
}

impl Dispatch<WlKeyboard, WlSeat> for State {
    fn event(
        state: &mut Self,
        _keyboard: &WlKeyboard,
        event: <WlKeyboard as wayland_client::Proxy>::Event,
        seat: &WlSeat,
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        let seat = state.seats.get_mut(seat).unwrap();
        let keyboard = seat.keyboard.as_mut().unwrap();

        match event {
            wl_keyboard::Event::Keymap { .. } => (),
            wl_keyboard::Event::Enter { surface, keys, .. } => {
                keyboard.surface = Some(surface.clone());

                // The order is arbitrary, but we need a fixed order for our tests.
                let mut keys: Vec<u32> = bytemuck::pod_collect_to_vec(&keys);
                keys.sort_unstable();

                let event = KeyboardEvent::Enter { keys };
                let surface = state.surfaces.get_mut(&surface).unwrap();
                surface.keyboard_events_received.push(event);
            }
            wl_keyboard::Event::Leave { .. } => {
                let surface = keyboard.surface.take().unwrap();

                let event = KeyboardEvent::Leave;
                let surface = state.surfaces.get_mut(&surface).unwrap();
                surface.keyboard_events_received.push(event);
            }
            wl_keyboard::Event::Key {
                key,
                state: key_state,
                ..
            } => {
                let key_state = key_state.into_result().unwrap();
                let surface = keyboard.surface.clone().unwrap();

                let event = KeyboardEvent::Key {
                    key,
                    state: key_state,
                };
                let surface = state.surfaces.get_mut(&surface).unwrap();
                surface.keyboard_events_received.push(event);
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                let surface = keyboard.surface.clone().unwrap();

                let event = KeyboardEvent::Modifiers {
                    depressed: mods_depressed,
                    latched: mods_latched,
                    locked: mods_locked,
                    group,
                };
                let surface = state.surfaces.get_mut(&surface).unwrap();
                surface.keyboard_events_received.push(event);
            }
            wl_keyboard::Event::RepeatInfo { .. } => (),
            _ => unreachable!(),
        }
    }
}

impl Dispatch<WlTouch, WlSeat> for State {
    fn event(
        state: &mut Self,
        _touch: &WlTouch,
        event: <WlTouch as wayland_client::Proxy>::Event,
        seat: &WlSeat,
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        let seat = state.seats.get_mut(seat).unwrap();
        let touch = seat.touch.as_mut().unwrap();

        match event {
            wl_touch::Event::Down {
                surface, id, x, y, ..
            } => {
                touch.surface = Some(surface.clone());
                let event = TouchEvent::Down {
                    id,
                    position: (x, y),
                };
                let surface = state.surfaces.get_mut(&surface).unwrap();
                surface.touch_events_received.push(event);
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                let surface = touch.surface.clone().unwrap();
                let event = TouchEvent::Motion {
                    id,
                    position: (x, y),
                };
                let surface = state.surfaces.get_mut(&surface).unwrap();
                surface.touch_events_received.push(event);
            }
            wl_touch::Event::Up { id, .. } => {
                let surface = touch.surface.clone().unwrap();
                let surface = state.surfaces.get_mut(&surface).unwrap();
                surface.touch_events_received.push(TouchEvent::Up { id });
            }
            wl_touch::Event::Cancel => {
                // wl_touch.cancel applies to every active point and ends the
                // sequence for this client, so it does not name a surface.
                let surface = touch.surface.take().unwrap();
                let surface = state.surfaces.get_mut(&surface).unwrap();
                surface.touch_events_received.push(TouchEvent::Cancel);
            }
            wl_touch::Event::Frame => {
                let Some(surface) = touch.surface.clone() else {
                    return;
                };
                let surface = state.surfaces.get_mut(&surface).unwrap();
                surface.touch_events_received.push(TouchEvent::Frame);
            }
            wl_touch::Event::Shape { .. } | wl_touch::Event::Orientation { .. } => (),
            _ => unreachable!(),
        }
    }
}

impl Dispatch<WlCompositor, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WlCompositor,
        _event: <WlCompositor as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        unreachable!()
    }
}

impl Dispatch<WlSubcompositor, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WlSubcompositor,
        _event: <WlSubcompositor as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        unreachable!()
    }
}

impl Dispatch<WlSubsurface, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WlSubsurface,
        _event: wl_subsurface::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        unreachable!()
    }
}

impl Dispatch<XdgWmBase, ()> for State {
    fn event(
        _state: &mut Self,
        xdg_wm_base: &XdgWmBase,
        event: <XdgWmBase as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            xdg_wm_base::Event::Ping { serial } => {
                xdg_wm_base.pong(serial);
            }
            _ => unreachable!(),
        }
    }
}

impl Dispatch<ZwlrLayerShellV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ZwlrLayerShellV1,
        _event: <ZwlrLayerShellV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        unreachable!()
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &ExtSessionLockSurfaceV1,
        event: <ExtSessionLockSurfaceV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                let lock_surface = state
                    .lock_surfaces
                    .iter_mut()
                    .find(|lock_surface| lock_surface.lock_surface == *proxy)
                    .unwrap();
                lock_surface
                    .configures_received
                    .push((serial, (width, height)));
            }
            _ => unreachable!(),
        }
    }
}

wayland_client::delegate_noop!(State: ExtSessionLockManagerV1);
wayland_client::delegate_noop!(State: ZwpIdleInhibitManagerV1);
wayland_client::delegate_noop!(State: ZwpIdleInhibitorV1);
wayland_client::delegate_noop!(State: ignore ExtSessionLockV1);
wayland_client::delegate_noop!(State: XdgPositioner);
wayland_client::delegate_noop!(State: ZwlrVirtualPointerManagerV1);
wayland_client::delegate_noop!(State: ZwlrVirtualPointerV1);

impl Dispatch<WlSurface, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WlSurface,
        event: <WlSurface as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::Enter { .. } => (),
            wl_surface::Event::Leave { .. } => (),
            wl_surface::Event::PreferredBufferScale { .. } => (),
            wl_surface::Event::PreferredBufferTransform { .. } => (),
            _ => unreachable!(),
        }
    }
}

impl Dispatch<XdgSurface, ()> for State {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: <XdgSurface as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            xdg_surface::Event::Configure { serial } => {
                if state
                    .popups
                    .iter()
                    .any(|popup| popup.xdg_surface == *xdg_surface)
                {
                    xdg_surface.ack_configure(serial);
                    return;
                }
                let window = state
                    .windows
                    .iter_mut()
                    .find(|w| w.xdg_surface == *xdg_surface)
                    .unwrap();
                let configure = window.pending_configure.clone();
                window.configures_received.push((serial, configure));
            }
            _ => unreachable!(),
        }
    }
}

impl Dispatch<XdgToplevel, ()> for State {
    fn event(
        state: &mut Self,
        xdg_toplevel: &XdgToplevel,
        event: <XdgToplevel as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        let window = state
            .windows
            .iter_mut()
            .find(|w| w.xdg_toplevel == *xdg_toplevel)
            .unwrap();

        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let configure = &mut window.pending_configure;
                configure.size = (width, height);
                configure.states = states
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|x| u32::from_ne_bytes(*x))
                    .flat_map(xdg_toplevel::State::try_from)
                    .collect();
            }
            xdg_toplevel::Event::Close => {
                window.close_requested = true;
            }
            xdg_toplevel::Event::ConfigureBounds { width, height } => {
                window.pending_configure.bounds = Some((width, height));
            }
            xdg_toplevel::Event::WmCapabilities { capabilities } => {
                window.wm_capabilities = capabilities
                    .chunks_exact(4)
                    .map(|bytes| u32::from_ne_bytes(bytes.try_into().unwrap()))
                    .filter_map(|value| xdg_toplevel::WmCapabilities::try_from(value).ok())
                    .collect();
            }
            _ => unreachable!(),
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: <ZwlrLayerSurfaceV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        let layer_surface = state
            .layers
            .iter_mut()
            .find(|w| w.layer_surface == *layer_surface)
            .unwrap();

        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                let configure = LayerConfigure {
                    size: (width, height),
                };
                layer_surface.configures_received.push((serial, configure));
            }
            zwlr_layer_surface_v1::Event::Closed => layer_surface.close_requested = true,
            _ => unreachable!(),
        }
    }
}

impl Dispatch<WlBuffer, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WlBuffer,
        event: <WlBuffer as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            wl_buffer::Event::Release => (),
            _ => unreachable!(),
        }
    }
}

impl Dispatch<WpSinglePixelBufferManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WpSinglePixelBufferManagerV1,
        _event: <WpSinglePixelBufferManagerV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        unreachable!()
    }
}

impl Dispatch<WpViewporter, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WpViewporter,
        _event: <WpViewporter as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        unreachable!()
    }
}

impl Dispatch<WpViewport, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WpViewport,
        _event: <WpViewport as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        unreachable!()
    }
}

impl Dispatch<ZwpInputMethodManagerV2, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpInputMethodManagerV2,
        _event: <ZwpInputMethodManagerV2 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpInputMethodV2, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpInputMethodV2,
        _event: <ZwpInputMethodV2 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpTextInputManagerV3,
        _event: <ZwpTextInputManagerV3 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTextInputV3, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpTextInputV3,
        _event: <ZwpTextInputV3 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpColorManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WpColorManagerV1,
        _event: <WpColorManagerV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        // supported_intent / supported_feature / supported_tf_named / supported_primaries_named /
        // done — all ignored; binding alone exercises the server's bind handler.
    }
}

impl Dispatch<WpColorManagementOutputV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WpColorManagementOutputV1,
        _event: wp_color_management_output_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpImageDescriptionV1, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &WpImageDescriptionV1,
        event: wp_image_description_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            // v1 event; sent to clients binding wp_color_manager_v1 version 1.
            wp_image_description_v1::Event::Ready { identity } => {
                state.ready_identities.push(identity);
            }
            // v2+ replacement with a 64-bit identity.
            wp_image_description_v1::Event::Ready2 {
                identity_hi,
                identity_lo,
            } => {
                assert_eq!(identity_hi, 0, "niri's identities fit in 32 bits");
                state.ready_identities.push(identity_lo);
            }
            _ => {}
        }
    }
}

impl Dispatch<WpColorManagementSurfaceFeedbackV1, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &WpColorManagementSurfaceFeedbackV1,
        event: wp_color_management_surface_feedback_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            wp_color_management_surface_feedback_v1::Event::PreferredChanged { identity } => {
                state.preferred_changed.push(identity);
            }
            wp_color_management_surface_feedback_v1::Event::PreferredChanged2 {
                identity_hi,
                identity_lo,
            } => {
                assert_eq!(identity_hi, 0, "niri's identities fit in 32 bits");
                state.preferred_changed.push(identity_lo);
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &WpImageDescriptionInfoV1,
        event: wp_image_description_info_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            wp_image_description_info_v1::Event::TfNamed { tf } => {
                state.info_tf = tf.into_result().ok();
            }
            wp_image_description_info_v1::Event::PrimariesNamed { primaries } => {
                state.info_primaries = primaries.into_result().ok();
            }
            wp_image_description_info_v1::Event::Luminances {
                min_lum,
                max_lum,
                reference_lum,
            } => {
                state.info_luminances = Some((min_lum, max_lum, reference_lum));
            }
            wp_image_description_info_v1::Event::TargetLuminance { min_lum, max_lum } => {
                state.info_target_luminance = Some((min_lum, max_lum));
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionCreatorParamsV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WpImageDescriptionCreatorParamsV1,
        _event: <WpImageDescriptionCreatorParamsV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        // No events.
    }
}

impl Dispatch<WpColorManagementSurfaceV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WpColorManagementSurfaceV1,
        _event: <WpColorManagementSurfaceV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        // No events.
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpKeyboardShortcutsInhibitManagerV1,
        _event: <ZwpKeyboardShortcutsInhibitManagerV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        unreachable!()
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpKeyboardShortcutsInhibitorV1,
        event: <ZwpKeyboardShortcutsInhibitorV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => (),
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => (),
            _ => unreachable!(),
        }
    }
}

impl Dispatch<XxHotkeyManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &XxHotkeyManagerV1,
        _event: <XxHotkeyManagerV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        unreachable!()
    }
}

impl Dispatch<XxHotkeyV1, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &XxHotkeyV1,
        event: <XxHotkeyV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        let event = match event {
            xx_hotkey_v1::Event::Bound => HotkeyEvent::Bound,
            xx_hotkey_v1::Event::Denied { message, .. } => HotkeyEvent::Denied(message),
            xx_hotkey_v1::Event::Revoked { message } => HotkeyEvent::Revoked(message),
            xx_hotkey_v1::Event::Triggered { .. } => HotkeyEvent::Triggered,
            xx_hotkey_v1::Event::Released { .. } => HotkeyEvent::Released,
        };
        state.hotkey_events.push(event);
    }
}

impl Dispatch<ZwlrOutputPowerManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ZwlrOutputPowerManagerV1,
        _event: zwlr_output_power_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        unreachable!()
    }
}

impl Dispatch<ZwlrOutputPowerV1, WlOutput> for State {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputPowerV1,
        event: zwlr_output_power_v1::Event,
        _data: &WlOutput,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let power = state
            .output_powers
            .iter_mut()
            .find(|power| power.control == *proxy)
            .unwrap();
        match event {
            zwlr_output_power_v1::Event::Mode { mode } => match mode.into_result() {
                Ok(zwlr_output_power_v1::Mode::On) => power.modes.push(true),
                Ok(zwlr_output_power_v1::Mode::Off) => power.modes.push(false),
                _ => unreachable!(),
            },
            zwlr_output_power_v1::Event::Failed => power.failed = true,
            _ => unreachable!(),
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            state.foreign_toplevels.push(ForeignToplevel {
                handle: toplevel,
                title: String::new(),
                app_id: String::new(),
                states: Vec::new(),
                closed: false,
            });
        }
    }

    wayland_client::event_created_child!(State, ZwlrForeignToplevelManagerV1, [
        0 => (ZwlrForeignToplevelHandleV1, ())
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let window = state
            .foreign_toplevels
            .iter_mut()
            .find(|w| w.handle == *proxy)
            .unwrap();
        match event {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => window.title = title,
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => window.app_id = app_id,
            zwlr_foreign_toplevel_handle_v1::Event::State { state } => {
                window.states = state
                    .chunks_exact(4)
                    .map(|bytes| u32::from_ne_bytes(bytes.try_into().unwrap()))
                    .filter_map(|value| {
                        zwlr_foreign_toplevel_handle_v1::State::try_from(value).ok()
                    })
                    .collect();
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => window.closed = true,
            _ => (),
        }
    }
}

impl Client {
    pub fn create_popup(&mut self, parent: &WlSurface) -> &mut Popup {
        let parent = self.window(parent).xdg_surface.clone();
        let state = &mut self.state;
        let surface = state
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&state.qh, ());
        let wm_base = state.xdg_wm_base.as_ref().unwrap();
        let xdg_surface = wm_base.get_xdg_surface(&surface, &state.qh, ());
        let positioner = wm_base.create_positioner(&state.qh, ());
        positioner.set_size(10, 10);
        positioner.set_anchor_rect(0, 0, 10, 10);
        let popup = xdg_surface.get_popup(Some(&parent), &positioner, &state.qh, ());
        positioner.destroy();
        state.popups.push(Popup {
            surface,
            xdg_surface,
            popup,
            done: false,
        });
        state.popups.last_mut().unwrap()
    }

    pub fn create_grabbed_popup(&mut self, parent: &WlSurface, serial: u32) -> &mut Popup {
        let seat = self.state.seat.clone().expect("seat not bound");
        let popup = self.create_popup(parent);
        popup.popup.grab(&seat, serial);
        popup
    }
}

impl Dispatch<XdgPopup, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &XdgPopup,
        event: xdg_popup::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_popup::Event::PopupDone = event {
            state
                .popups
                .iter_mut()
                .find(|popup| popup.popup == *proxy)
                .unwrap()
                .done = true;
        }
    }
}
