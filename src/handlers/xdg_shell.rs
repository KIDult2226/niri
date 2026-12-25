use std::cell::Cell;

use calloop::Interest;
use niri_config::PresetSize;
use niri_ipc::Event;
use serde::Deserialize;
use smithay::backend::input::InputTime;
use smithay::desktop::{
    find_popup_root_surface, get_popup_toplevel_coords, layer_map_for_output, utils, LayerSurface,
    PopupGrab, PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab, PopupUngrabStrategy,
    Window, WindowSurfaceType,
};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, Focus, GestureHoldBeginEvent, GestureHoldEndEvent,
    GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
    GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData,
    MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
};
use smithay::input::tablet::TabletSeatTrait;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_positioner::ConstraintAdjustment;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{self};
use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration;
use smithay::reexports::wayland_server::protocol::wl_output;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{self, Resource, WEnum};
use smithay::utils::{Logical, Point, Rectangle, Serial};
use smithay::wayland::compositor::{
    add_blocker, add_pre_commit_hook, with_states, BufferAssignment, CompositorHandler as _,
    HookId, SurfaceAttributes,
};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::input_method::InputMethodSeat;
use smithay::wayland::shell::kde::decoration::{KdeDecorationHandler, KdeDecorationState};
use smithay::wayland::shell::wlr_layer::{self, Layer};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
    XdgToplevelSurfaceData,
};
use smithay::wayland::xdg_foreign::{XdgForeignHandler, XdgForeignState};
use tracing::field::Empty;

use crate::input::move_grab::MoveGrab;
use crate::input::resize_grab::ResizeGrab;
use crate::input::{AnyStartData, DOUBLE_CLICK_TIME};
use crate::layout::ActivateWindow;
use crate::niri::{CastTarget, PopupGrabState, State};
use crate::render_helpers::popup_animation;
use crate::utils::transaction::Transaction;
use crate::utils::{
    get_credentials_for_surface, get_monotonic_time, output_matches_name, send_scale_transform,
    update_tiled_state, with_toplevel_role, ResizeEdge,
};
use crate::window::unmapped::PlaceholderLaunch;
use crate::window::{InitialConfigureState, ResolvedWindowRules, Unmapped, WindowRef};

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.niri.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let wl_surface = surface.wl_surface().clone();
        let launch = self.read_placeholder_launch(&wl_surface);
        let mut unmapped = Unmapped::new(Window::new_wayland_window(surface));
        if let Some((placeholder, pid)) = launch {
            unmapped.placeholder_launch = Some(placeholder);
            unmapped.placeholder_pid = Some(pid);
        }
        let existing = self.niri.unmapped_windows.insert(wl_surface, unmapped);
        assert!(existing.is_none());
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        let popup = PopupKind::Xdg(surface);
        if let Ok(root) = find_popup_root_surface(&popup) {
            if self
                .niri
                .layout
                .find_managed_window_and_output(&root)
                .is_some_and(|(mapped, _)| mapped.is_minimized())
            {
                if let PopupKind::Xdg(surface) = &popup {
                    surface.send_popup_done();
                }
                return;
            }
        }
        self.unconstrain_popup(&popup);
        popup_animation::ensure_popup(
            &popup,
            self.niri.clock.clone(),
            self.niri.config.borrow().animations.popup.0,
        );

        if let Err(err) = self.niri.popups.track_popup(popup) {
            warn!("error tracking popup: {err:?}");
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, _seat: WlSeat, serial: Serial) {
        let wl_surface = surface.wl_surface();

        let mut grab_start_data = None;

        // See if this comes from a pointer grab.
        let pointer = self.niri.seat.get_pointer().unwrap();
        pointer.with_grab(|grab_serial, grab| {
            if grab_serial == serial {
                let start_data = grab.start_data();
                if let Some((focus, _)) = &start_data.focus {
                    if focus.id().same_client_as(&wl_surface.id()) {
                        // Deny move requests from DnD grabs to work around
                        // https://gitlab.gnome.org/GNOME/gtk/-/issues/7113
                        let is_dnd_grab = Self::is_dnd_grab(grab.as_any());

                        if !is_dnd_grab {
                            grab_start_data = Some(AnyStartData::Pointer(start_data.clone()));
                        }
                    }
                }
            }
        });

        // See if this comes from a touch grab.
        if let Some(touch) = self.niri.seat.get_touch() {
            touch.with_grab(|grab_serial, grab| {
                if grab_serial == serial {
                    let start_data = grab.start_data();
                    if let Some((focus, _)) = &start_data.focus {
                        if focus.id().same_client_as(&wl_surface.id()) {
                            // Deny move requests from DnD grabs to work around
                            // https://gitlab.gnome.org/GNOME/gtk/-/issues/7113
                            let is_dnd_grab = Self::is_dnd_grab(grab.as_any());

                            if !is_dnd_grab {
                                grab_start_data = Some(AnyStartData::Touch(start_data.clone()));
                            }
                        }
                    }
                }
            });
        }

        // See if this comes from a tablet tool grab.
        let mut tablet_tool = None;
        let tools = self.niri.seat.tablet_seat().get_tools();
        for tool in tools.values() {
            let found = tool.with_grab(|grab_serial, grab| {
                if grab_serial == serial {
                    let start_data = grab.start_data();
                    if let Some((focus, _)) = &start_data.focus {
                        if focus.id().same_client_as(&wl_surface.id()) {
                            // Deny move requests from DnD grabs to work around
                            // https://gitlab.gnome.org/GNOME/gtk/-/issues/7113
                            let is_dnd_grab = Self::is_dnd_grab(grab.as_any());

                            if !is_dnd_grab {
                                grab_start_data =
                                    Some(AnyStartData::TabletTool(start_data.clone()));
                                tablet_tool = Some(tool.clone());
                                return true;
                            }
                        }
                    }
                }
                false
            });
            if found == Some(true) {
                break;
            }
        }

        let Some(start_data) = grab_start_data else {
            return;
        };

        let Some((mapped, output)) = self.niri.layout.find_window_and_output(wl_surface) else {
            return;
        };

        let Some(output) = output else {
            return;
        };

        let window = mapped.window.clone();
        let output = output.clone();

        match &start_data {
            AnyStartData::Pointer(_) => {
                if let Some(grab) = MoveGrab::new(self, start_data, window.clone(), true, None) {
                    pointer.set_grab(self, grab, serial, Focus::Clear);
                }
            }
            AnyStartData::Touch(_) => {
                let touch = self.niri.seat.get_touch().unwrap();
                if let Some(grab) = MoveGrab::new(self, start_data, window.clone(), true, None) {
                    touch.set_grab(self, grab, serial);
                }
            }
            AnyStartData::TabletTool(_) => {
                if let Some(grab) = MoveGrab::new(self, start_data, window.clone(), true, None) {
                    let time = InputTime::now();
                    tablet_tool
                        .unwrap()
                        .set_grab(self, grab, time, serial, Focus::Clear);
                }
            }
        }

        self.niri.queue_redraw(&output);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: WlSeat,
        serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        let wl_surface = surface.wl_surface();

        let mut grab_start_data = None;

        // See if this comes from a pointer grab.
        let pointer = self.niri.seat.get_pointer().unwrap();
        if pointer.has_grab(serial) {
            if let Some(start_data) = pointer.grab_start_data() {
                if let Some((focus, _)) = &start_data.focus {
                    if focus.id().same_client_as(&wl_surface.id()) {
                        grab_start_data = Some(AnyStartData::Pointer(start_data));
                    }
                }
            }
        }

        // See if this comes from a touch grab.
        if let Some(touch) = self.niri.seat.get_touch() {
            if touch.has_grab(serial) {
                if let Some(start_data) = touch.grab_start_data() {
                    if let Some((focus, _)) = &start_data.focus {
                        if focus.id().same_client_as(&wl_surface.id()) {
                            grab_start_data = Some(AnyStartData::Touch(start_data));
                        }
                    }
                }
            }
        }

        // See if this comes from a tablet tool grab.
        let mut tablet_tool = None;
        let tools = self.niri.seat.tablet_seat().get_tools();
        'outer: for tool in tools.values() {
            if tool.has_grab(serial) {
                if let Some(start_data) = tool.grab_start_data() {
                    if let Some((focus, _)) = &start_data.focus {
                        if focus.id().same_client_as(&wl_surface.id()) {
                            grab_start_data = Some(AnyStartData::TabletTool(start_data));
                            tablet_tool = Some(tool.clone());
                            break 'outer;
                        }
                    }
                }
            }
        }

        let Some(start_data) = grab_start_data else {
            return;
        };

        let Some((mapped, _)) = self.niri.layout.find_window_and_output(wl_surface) else {
            return;
        };

        let edges = ResizeEdge::from(edges);
        let window = mapped.window.clone();

        // See if we got a double resize-click gesture.
        let time = get_monotonic_time();
        let last_cell = mapped.last_interactive_resize_start();
        let mut last = last_cell.get();
        last_cell.set(Some((time, edges)));

        // Floating windows don't have either of the double-resize-click gestures, so just allow it
        // to resize.
        if mapped.is_floating() {
            last = None;
            last_cell.set(None);
        }

        if let Some((last_time, last_edges)) = last {
            if time.saturating_sub(last_time) <= DOUBLE_CLICK_TIME {
                // Allow quick resize after a triple click.
                last_cell.set(None);

                let intersection = edges.intersection(last_edges);
                if intersection.intersects(ResizeEdge::LEFT_RIGHT) {
                    // FIXME: don't activate once we can pass specific windows to actions.
                    self.niri.layout.activate_window(&window);
                    self.niri.layer_shell_on_demand_focus = None;
                    self.niri.layout.toggle_full_width();
                }
                if intersection.intersects(ResizeEdge::TOP_BOTTOM) {
                    self.niri.layer_shell_on_demand_focus = None;
                    self.niri.layout.reset_window_height(Some(&window));
                }
                // FIXME: granular.
                self.niri.queue_redraw_all();
                return;
            }
        }

        if !self
            .niri
            .layout
            .interactive_resize_begin(window.clone(), edges)
        {
            return;
        }

        match start_data {
            AnyStartData::Pointer(_) => {
                let grab = ResizeGrab::new(start_data, window);
                pointer.set_grab(self, grab, serial, Focus::Clear);
            }
            AnyStartData::Touch(_) => {
                let touch = self.niri.seat.get_touch().unwrap();
                let grab = ResizeGrab::new(start_data, window);
                touch.set_grab(self, grab, serial);
            }
            AnyStartData::TabletTool(_) => {
                let grab = ResizeGrab::new(start_data, window);
                let time = InputTime::now();
                tablet_tool
                    .unwrap()
                    .set_grab(self, grab, time, serial, Focus::Clear);
            }
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            let geometry = positioner.get_geometry();
            state.geometry = geometry;
            state.positioner = positioner;
        });
        self.unconstrain_popup(&PopupKind::Xdg(surface.clone()));
        surface.send_repositioned(token);
    }

    fn grab(&mut self, surface: PopupSurface, _seat: WlSeat, serial: Serial) {
        let popup = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&popup) else {
            trace!("ignoring popup grab because no root surface");
            return;
        };

        // We need to hand out the grab in a way consistent with what update_keyboard_focus()
        // thinks the current focus is, otherwise it will desync and cause weird issues with
        // keyboard focus being at the wrong place.
        if self.niri.exit_confirm_dialog.is_open() {
            trace!("ignoring popup grab because the exit confirm dialog is open");
            let _ = PopupManager::dismiss_popup(&root, &popup);
            return;
        } else if self.niri.is_locked() {
            if Some(&root) != self.niri.lock_surface_focus().as_ref() {
                trace!("ignoring popup grab because the session is locked");
                let _ = PopupManager::dismiss_popup(&root, &popup);
                return;
            }
        } else if self.niri.screenshot_ui.is_open() {
            trace!("ignoring popup grab because the screenshot UI is open");
            let _ = PopupManager::dismiss_popup(&root, &popup);
            return;
        } else if let Some(output) = self.niri.layout.active_output() {
            let layers = layer_map_for_output(output);

            // FIXME: somewhere here we probably need to check is_overview_open to match the logic
            // in update_keyboard_focus().

            if let Some(layer) = layers.layer_for_surface(&root, WindowSurfaceType::TOPLEVEL) {
                // This is a grab for a layer surface.

                if let Some(mapped) = self.niri.mapped_layer_surfaces.get(layer) {
                    if mapped.place_within_backdrop() {
                        trace!("ignoring popup grab for a layer surface within overview backdrop");
                        let _ = PopupManager::dismiss_popup(&root, &popup);
                        return;
                    }
                }

                let mon = self.niri.layout.monitor_for_output(output).unwrap();
                if mon.render_above_top_layer() && layer.layer() != Layer::Overlay {
                    trace!("ignoring popup grab for a layer surface below fullscreen window");
                    let _ = PopupManager::dismiss_popup(&root, &popup);
                    return;
                }
            } else {
                // This is a grab for a regular window; check that there's no layer surface with a
                // higher input priority.

                if layers.layers_on(Layer::Overlay).any(|l| {
                    (l.cached_state().keyboard_interactivity
                        == wlr_layer::KeyboardInteractivity::Exclusive
                        || Some(l) == self.niri.layer_shell_on_demand_focus.as_ref())
                        && self.niri.mapped_layer_surfaces.contains_key(l)
                }) {
                    trace!("ignoring toplevel popup grab because the overlay layer has focus");
                    let _ = PopupManager::dismiss_popup(&root, &popup);
                    return;
                }

                let mon = self.niri.layout.monitor_for_output(output).unwrap();
                if !mon.render_above_top_layer()
                    && layers.layers_on(Layer::Top).any(|l| {
                        (l.cached_state().keyboard_interactivity
                            == wlr_layer::KeyboardInteractivity::Exclusive
                            || Some(l) == self.niri.layer_shell_on_demand_focus.as_ref())
                            && self.niri.mapped_layer_surfaces.contains_key(l)
                    })
                {
                    trace!("ignoring toplevel popup grab because the top layer has focus");
                    let _ = PopupManager::dismiss_popup(&root, &popup);
                    return;
                }

                let layout_focus = self.niri.layout.focus();
                if Some(&root) != layout_focus.map(|win| win.toplevel().wl_surface()) {
                    trace!("ignoring toplevel popup grab because another window has focus");
                    let _ = PopupManager::dismiss_popup(&root, &popup);
                    return;
                }
            }
        } else {
            trace!("ignoring popup grab because no output is active");
            let _ = PopupManager::dismiss_popup(&root, &popup);
            return;
        }

        let seat = &self.niri.seat;
        let mut grab = match self
            .niri
            .popups
            .grab_popup(root.clone(), popup, seat, serial)
        {
            Ok(grab) => grab,
            Err(err) => {
                trace!("ignoring popup grab: {err:?}");
                return;
            }
        };

        let keyboard = seat.get_keyboard().unwrap();
        let pointer = seat.get_pointer().unwrap();

        // Smithay cannot do overlapping grabs, so if we have an IME keyboard grab, don't overwrite
        // it with a popup keyboard grab. This makes the popup menu work in Telegram while an IME
        // is active (otherwise it hits the grab mismatch check below).
        //
        // The second check is for layer surfaces that can't receive keyboard focus, without it
        // popups don't work properly in Waybar (GTK 3).
        let can_receive_keyboard_focus = !self.niri.seat.input_method().keyboard_grabbed()
            && self
                .niri
                .layout
                .active_output()
                .and_then(|output| {
                    layer_map_for_output(output)
                        .layer_for_surface(&root, WindowSurfaceType::TOPLEVEL)
                        .map(|layer_surface| layer_surface.can_receive_keyboard_focus())
                })
                .unwrap_or(true);

        let keyboard_grab_mismatches = keyboard.is_grabbed()
            && !(keyboard.has_grab(serial)
                || grab.previous_serial().is_none_or(|s| keyboard.has_grab(s)));
        let pointer_grab_mismatches = pointer.is_grabbed()
            && !(pointer.has_grab(serial)
                || grab.previous_serial().is_none_or(|s| pointer.has_grab(s)));
        if (can_receive_keyboard_focus && keyboard_grab_mismatches) || pointer_grab_mismatches {
            trace!("ignoring popup grab because of current grab mismatch");
            grab.ungrab(PopupUngrabStrategy::All);
            return;
        }

        trace!("new grab for root {:?}", root);
        if can_receive_keyboard_focus {
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        pointer.set_grab(
            self,
            TrustedInputPopupPointerGrab::new(&grab),
            serial,
            Focus::Keep,
        );
        self.niri.popup_grab = Some(PopupGrabState {
            root,
            grab,
            has_keyboard_grab: can_receive_keyboard_focus,
        });
    }

    fn minimize_request(&mut self, toplevel: ToplevelSurface) {
        if let Some((mapped, _)) = self
            .niri
            .layout
            .find_managed_window_and_output(toplevel.wl_surface())
        {
            self.minimize_window(Some(mapped.id()));
        } else if let Some(unmapped) = self.niri.unmapped_windows.get_mut(toplevel.wl_surface()) {
            unmapped.wants_minimized = true;
        }
    }

    fn maximize_request(&mut self, toplevel: ToplevelSurface) {
        if let Some((mapped, _)) = self
            .niri
            .layout
            .find_managed_window_and_output_mut(toplevel.wl_surface())
        {
            // A configure is required in response to this event regardless if there are pending
            // changes.
            mapped.set_needs_configure();

            let window = mapped.window.clone();
            self.niri
                .layout
                .set_column_maximized_request(&window, true, false);
        } else if let Some(unmapped) = self.niri.unmapped_windows.get_mut(toplevel.wl_surface()) {
            match &mut unmapped.state {
                InitialConfigureState::NotConfigured {
                    wants_maximized, ..
                } => {
                    *wants_maximized = true;

                    // The required configure will be the initial configure.
                }
                InitialConfigureState::Configured {
                    rules,
                    output,
                    is_pending_maximized,
                    is_pending_column_maximized,
                    ..
                } => {
                    // Figure out the monitor following a similar logic to initial configure.
                    // FIXME: deduplicate.
                    let mon = output
                        .as_ref()
                        .and_then(|o| self.niri.layout.monitor_for_output(o))
                        .map(|mon| (mon, false))
                        // If not, check if we have a parent with a monitor.
                        .or_else(|| {
                            toplevel
                                .parent()
                                .and_then(|parent| self.niri.layout.find_window_and_output(&parent))
                                .and_then(|(_win, output)| output)
                                .and_then(|o| self.niri.layout.monitor_for_output(o))
                                .map(|mon| (mon, true))
                        })
                        // If not, fall back to the active monitor.
                        .or_else(|| {
                            self.niri
                                .layout
                                .active_monitor_ref()
                                .map(|mon| (mon, false))
                        });

                    *output = mon
                        .filter(|(_, parent)| !parent)
                        .map(|(mon, _)| mon.output().clone());
                    let mon = mon.map(|(mon, _)| mon);

                    let ws = mon
                        .map(|mon| mon.active_workspace_ref())
                        .or_else(|| self.niri.layout.active_workspace());

                    if let Some(ws) = ws {
                        // If the window is pending fullscreen, then this will do nothing. But
                        // that's expected: the window remains fullscreen, and we simply remember
                        // that it is now pending maximized.
                        let maximize_as_column = rules.open_maximized_to_edges != Some(true);
                        *is_pending_maximized = !maximize_as_column;
                        *is_pending_column_maximized = maximize_as_column;
                        toplevel.with_pending_state(|state| {
                            if !state.states.contains(xdg_toplevel::State::Fullscreen) {
                                state.states.set(xdg_toplevel::State::Maximized);
                            }
                        });
                        ws.configure_new_window(
                            &unmapped.window,
                            None,
                            None,
                            false,
                            rules,
                            maximize_as_column,
                        );
                    }

                    // We already sent the initial configure, so we need to reconfigure.
                    toplevel.send_configure();
                }
            }
        } else {
            error!("couldn't find the toplevel in maximize_request()");
            toplevel.send_configure();
        }
    }

    fn unmaximize_request(&mut self, toplevel: ToplevelSurface) {
        if let Some((mapped, _)) = self
            .niri
            .layout
            .find_managed_window_and_output_mut(toplevel.wl_surface())
        {
            // A configure is required in response to this event regardless if there are pending
            // changes.
            mapped.set_needs_configure();

            let window = mapped.window.clone();
            self.niri
                .layout
                .set_column_maximized_request(&window, false, false);
        } else if let Some(unmapped) = self.niri.unmapped_windows.get_mut(toplevel.wl_surface()) {
            match &mut unmapped.state {
                InitialConfigureState::NotConfigured {
                    wants_maximized, ..
                } => {
                    *wants_maximized = false;

                    // The required configure will be the initial configure.
                }
                InitialConfigureState::Configured {
                    rules,
                    width,
                    height,
                    floating_width,
                    floating_height,
                    is_full_width,
                    output,
                    workspace_name,
                    is_pending_maximized,
                    is_pending_column_maximized,
                } => {
                    // Figure out the monitor following a similar logic to initial configure.
                    // FIXME: deduplicate.
                    let mon = workspace_name
                        .as_deref()
                        .and_then(|name| self.niri.layout.monitor_for_workspace(name))
                        .map(|mon| (mon, false));

                    let mon = mon.or_else(|| {
                        output
                            .as_ref()
                            .and_then(|o| self.niri.layout.monitor_for_output(o))
                            .map(|mon| (mon, false))
                            // If not, check if we have a parent with a monitor.
                            .or_else(|| {
                                toplevel
                                    .parent()
                                    .and_then(|parent| {
                                        self.niri.layout.find_window_and_output(&parent)
                                    })
                                    .and_then(|(_win, output)| output)
                                    .and_then(|o| self.niri.layout.monitor_for_output(o))
                                    .map(|mon| (mon, true))
                            })
                            // If not, fall back to the active monitor.
                            .or_else(|| {
                                self.niri
                                    .layout
                                    .active_monitor_ref()
                                    .map(|mon| (mon, false))
                            })
                    });

                    *output = mon
                        .filter(|(_, parent)| !parent)
                        .map(|(mon, _)| mon.output().clone());
                    let mon = mon.map(|(mon, _)| mon);

                    let ws = workspace_name
                        .as_deref()
                        .and_then(|name| mon.map(|mon| mon.find_named_workspace(name)))
                        .unwrap_or_else(|| {
                            mon.map(|mon| mon.active_workspace_ref())
                                .or_else(|| self.niri.layout.active_workspace())
                        });

                    if let Some(ws) = ws {
                        // If the window is pending fullscreen, then this will do nothing since
                        // then the Maximized state is already unset. But that's expected: the
                        // window remains fullscreen, and we simply remember that it is no
                        // longer pending maximized.
                        *is_pending_maximized = false;
                        *is_pending_column_maximized = false;
                        toplevel.with_pending_state(|state| {
                            state.states.unset(xdg_toplevel::State::Maximized);
                        });

                        let is_floating = rules.compute_open_floating(&toplevel);
                        let configure_width = if is_floating {
                            *floating_width
                        } else if *is_full_width {
                            Some(PresetSize::Proportion(1.))
                        } else {
                            *width
                        };
                        let configure_height = if is_floating {
                            *floating_height
                        } else {
                            *height
                        };
                        ws.configure_new_window(
                            &unmapped.window,
                            configure_width,
                            configure_height,
                            is_floating,
                            rules,
                            false,
                        );
                    }

                    // We already sent the initial configure, so we need to reconfigure.
                    toplevel.send_configure();
                }
            }
        } else {
            error!("couldn't find the toplevel in unmaximize_request()");
            toplevel.send_configure();
        }
    }

    fn fullscreen_request(
        &mut self,
        toplevel: ToplevelSurface,
        wl_output: Option<wl_output::WlOutput>,
    ) {
        let requested_output = wl_output.and_then(|o| self.niri.output_from_resource(&o));

        if let Some((mapped, current_output)) = self
            .niri
            .layout
            .find_managed_window_and_output_mut(toplevel.wl_surface())
        {
            // A configure is required in response to this event regardless if there are pending
            // changes.
            mapped.set_needs_configure();

            let window = mapped.window.clone();
            let is_minimized = mapped.is_minimized();

            if let Some(requested_output) = requested_output {
                if !is_minimized && Some(&requested_output) != current_output {
                    self.niri.layout.move_to_output(
                        Some(&window),
                        &requested_output,
                        None,
                        ActivateWindow::Smart,
                    );
                }
            }

            self.niri.layout.set_fullscreen(&window, true);
        } else if let Some(unmapped) = self.niri.unmapped_windows.get_mut(toplevel.wl_surface()) {
            match &mut unmapped.state {
                InitialConfigureState::NotConfigured {
                    wants_fullscreen, ..
                } => {
                    *wants_fullscreen = Some(requested_output);

                    // The required configure will be the initial configure.
                }
                InitialConfigureState::Configured { rules, output, .. } => {
                    // Figure out the monitor following a similar logic to initial configure.
                    // FIXME: deduplicate.
                    let mon = requested_output
                        .as_ref()
                        // If none requested, try currently configured output.
                        .or(output.as_ref())
                        .and_then(|o| self.niri.layout.monitor_for_output(o))
                        .map(|mon| (mon, false))
                        // If not, check if we have a parent with a monitor.
                        .or_else(|| {
                            toplevel
                                .parent()
                                .and_then(|parent| self.niri.layout.find_window_and_output(&parent))
                                .and_then(|(_win, output)| output)
                                .and_then(|o| self.niri.layout.monitor_for_output(o))
                                .map(|mon| (mon, true))
                        })
                        // If not, fall back to the active monitor.
                        .or_else(|| {
                            self.niri
                                .layout
                                .active_monitor_ref()
                                .map(|mon| (mon, false))
                        });

                    *output = mon
                        .filter(|(_, parent)| !parent)
                        .map(|(mon, _)| mon.output().clone());
                    let mon = mon.map(|(mon, _)| mon);

                    let ws = mon
                        .map(|mon| mon.active_workspace_ref())
                        .or_else(|| self.niri.layout.active_workspace());

                    if let Some(ws) = ws {
                        toplevel.with_pending_state(|state| {
                            state.states.set(xdg_toplevel::State::Fullscreen);
                            state.states.unset(xdg_toplevel::State::Maximized);
                        });
                        ws.configure_new_window(&unmapped.window, None, None, false, rules, false);
                    }

                    // We already sent the initial configure, so we need to reconfigure.
                    toplevel.send_configure();
                }
            }
        } else {
            error!("couldn't find the toplevel in fullscreen_request()");
            toplevel.send_configure();
        }
    }

    fn unfullscreen_request(&mut self, toplevel: ToplevelSurface) {
        if let Some((mapped, _)) = self
            .niri
            .layout
            .find_managed_window_and_output_mut(toplevel.wl_surface())
        {
            // A configure is required in response to this event regardless if there are pending
            // changes.
            mapped.set_needs_configure();

            let window = mapped.window.clone();
            self.niri.layout.set_fullscreen(&window, false);
        } else if let Some(unmapped) = self.niri.unmapped_windows.get_mut(toplevel.wl_surface()) {
            match &mut unmapped.state {
                InitialConfigureState::NotConfigured {
                    wants_fullscreen, ..
                } => {
                    *wants_fullscreen = None;

                    // The required configure will be the initial configure.
                }
                InitialConfigureState::Configured {
                    rules,
                    width,
                    height,
                    floating_width,
                    floating_height,
                    is_full_width,
                    output,
                    workspace_name,
                    is_pending_maximized,
                    is_pending_column_maximized,
                } => {
                    // Figure out the monitor following a similar logic to initial configure.
                    // FIXME: deduplicate.
                    let mon = workspace_name
                        .as_deref()
                        .and_then(|name| self.niri.layout.monitor_for_workspace(name))
                        .map(|mon| (mon, false));

                    let mon = mon.or_else(|| {
                        output
                            .as_ref()
                            .and_then(|o| self.niri.layout.monitor_for_output(o))
                            .map(|mon| (mon, false))
                            // If not, check if we have a parent with a monitor.
                            .or_else(|| {
                                toplevel
                                    .parent()
                                    .and_then(|parent| {
                                        self.niri.layout.find_window_and_output(&parent)
                                    })
                                    .and_then(|(_win, output)| output)
                                    .and_then(|o| self.niri.layout.monitor_for_output(o))
                                    .map(|mon| (mon, true))
                            })
                            // If not, fall back to the active monitor.
                            .or_else(|| {
                                self.niri
                                    .layout
                                    .active_monitor_ref()
                                    .map(|mon| (mon, false))
                            })
                    });

                    *output = mon
                        .filter(|(_, parent)| !parent)
                        .map(|(mon, _)| mon.output().clone());
                    let mon = mon.map(|(mon, _)| mon);

                    let ws = workspace_name
                        .as_deref()
                        .and_then(|name| mon.map(|mon| mon.find_named_workspace(name)))
                        .unwrap_or_else(|| {
                            mon.map(|mon| mon.active_workspace_ref())
                                .or_else(|| self.niri.layout.active_workspace())
                        });

                    if let Some(ws) = ws {
                        toplevel.with_pending_state(|state| {
                            state.states.unset(xdg_toplevel::State::Fullscreen);

                            if *is_pending_maximized || *is_pending_column_maximized {
                                state.states.set(xdg_toplevel::State::Maximized);
                            }
                        });

                        let is_floating = rules.compute_open_floating(&toplevel);
                        let configure_width = if is_floating && !*is_pending_column_maximized {
                            *floating_width
                        } else if *is_full_width || *is_pending_column_maximized {
                            Some(PresetSize::Proportion(1.))
                        } else {
                            *width
                        };
                        let configure_height = if is_floating && !*is_pending_column_maximized {
                            *floating_height
                        } else {
                            *height
                        };
                        ws.configure_new_window(
                            &unmapped.window,
                            configure_width,
                            configure_height,
                            is_floating,
                            rules,
                            *is_pending_column_maximized,
                        );
                    }

                    // We already sent the initial configure, so we need to reconfigure.
                    toplevel.send_configure();
                }
            }
        } else {
            error!("couldn't find the toplevel in unfullscreen_request()");
            toplevel.send_configure();
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(unmapped) = self.niri.unmapped_windows.remove(surface.wl_surface()) {
            // An unmapped toplevel got destroyed.
            //
            // If it had already spent its process's launch environment, give it
            // back: the launch may still map the app's real window, and a click
            // that never produced a window must not go to another one.
            if let Some(pid) = unmapped.placeholder_pid {
                self.niri.consumed_placeholder_pids.remove(&pid);
            }
            return;
        }

        let win_out = self
            .niri
            .layout
            .find_managed_window_and_output(surface.wl_surface());

        let Some((mapped, output)) = win_out else {
            // I have no idea how this can happen, but I saw it happen once, in a weird interaction
            // involving laptop going to sleep and resuming.
            error!("toplevel missing from both unmapped_windows and layout");
            return;
        };
        let window = mapped.window.clone();
        let output = output.cloned();

        let id = mapped.id();
        self.niri
            .stop_casts_for_target(CastTarget::Window { id: id.get() });

        self.store_unmap_snapshot(&window, output.as_ref());

        let transaction = Transaction::new();
        let blocker = transaction.blocker();
        self.backend.with_primary_renderer(|renderer| {
            self.niri
                .layout
                .start_close_animation_for_window(renderer, &window, blocker);
        });

        let active_window = self.niri.layout.focus().map(|m| &m.window);
        let was_active = active_window == Some(&window);

        self.niri.window_mru_ui.remove_window(id);
        self.niri.layout.forget_window_animation_targets(&window);
        self.niri.layout.remove_window(&window, transaction.clone());

        let surface = surface.wl_surface();
        // This check is necessary because implicit resource destruction is done with
        // undefined order, so the surface might get destroyed before toplevel_destroyed() is
        // called. In this case, adding the default pre-commit hook here would leak it, since the
        // place that removes it is WlSurface::destroyed(), which had already been called by now.
        if surface.is_alive() {
            self.add_default_dmabuf_pre_commit_hook(surface);
        }

        // If this is the only instance, then this transaction will complete immediately, so no
        // need to set the timer.
        if !transaction.is_last() {
            transaction.register_deadline_timer(&self.niri.event_loop);
        }

        if was_active {
            self.maybe_warp_cursor_to_focus();
        }

        if let Some(output) = output {
            self.niri.queue_redraw(&output);
            self.niri.queue_redraw_mru_output();
        }
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        if let Some(output) = self.output_for_popup(&PopupKind::Xdg(surface)) {
            self.niri.queue_redraw(&output.clone());
        }
    }

    fn app_id_changed(&mut self, toplevel: ToplevelSurface) {
        self.update_window_rules(&toplevel);
    }

    fn title_changed(&mut self, toplevel: ToplevelSurface) {
        self.update_window_rules(&toplevel);
    }

    fn parent_changed(&mut self, toplevel: ToplevelSurface) {
        let Some(parent) = toplevel.parent() else {
            return;
        };

        if let Some((mapped, output)) = self.niri.layout.find_window_and_output_mut(&parent) {
            let output = output.cloned();
            let window = mapped.window.clone();
            if self.niri.layout.descendants_added(&window) {
                if let Some(output) = output {
                    self.niri.queue_redraw(&output);
                }
            }
        }
    }
}

impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        // If we want CSD, we hide this global altogether.
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: zxdg_toplevel_decoration_v1::Mode) {
        // Set whatever the client wants, rather than our preferred mode. This especially matters
        // for SDL2 which has a bug where forcing a different (client-side) decoration mode during
        // their window creation sequence would leave the window permanently hidden.
        //
        // https://github.com/libsdl-org/SDL/issues/8173
        //
        // The bug has been fixed, but there's a ton of apps which will use the buggy version for a
        // long while...
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(mode);
        });

        // A configure is required in response to this event. However, if an initial configure
        // wasn't sent, then we will send this as part of the initial configure later.
        if toplevel.is_initial_configure_sent() {
            // If this is a mapped window, flag it as needs configure to avoid duplicate configures.
            let surface = toplevel.wl_surface();
            if let Some((mapped, _)) = self.niri.layout.find_managed_window_and_output_mut(surface)
            {
                mapped.set_needs_configure();
            } else {
                toplevel.send_configure();
            }
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        // If we want CSD, we hide this global altogether.
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });

        // A configure is required in response to this event. However, if an initial configure
        // wasn't sent, then we will send this as part of the initial configure later.
        if toplevel.is_initial_configure_sent() {
            // If this is a mapped window, flag it as needs configure to avoid duplicate configures.
            let surface = toplevel.wl_surface();
            if let Some((mapped, _)) = self.niri.layout.find_managed_window_and_output_mut(surface)
            {
                mapped.set_needs_configure();
            } else {
                toplevel.send_configure();
            }
        }
    }

    fn decoration_destroyed(&mut self, _toplevel: ToplevelSurface) {
        // We rely on Smithay's decoration_mode (which it resets on its own), and don't track any
        // state on our own. Nothing to do here.
    }
}

/// Whether KDE server decorations are in use.
#[derive(Default, Clone)]
pub struct KdeDecorationsModeState {
    server: Cell<bool>,
}

impl KdeDecorationsModeState {
    pub fn is_server(&self) -> bool {
        self.server.get()
    }
}

impl KdeDecorationHandler for State {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.niri.kde_decoration_state
    }

    fn request_mode(
        &mut self,
        surface: &WlSurface,
        decoration: &org_kde_kwin_server_decoration::OrgKdeKwinServerDecoration,
        mode: wayland_server::WEnum<org_kde_kwin_server_decoration::Mode>,
    ) {
        let WEnum::Value(mode) = mode else {
            return;
        };

        decoration.mode(mode);

        with_states(surface, |states| {
            let state = states
                .data_map
                .get_or_insert(KdeDecorationsModeState::default);
            state
                .server
                .set(mode == org_kde_kwin_server_decoration::Mode::Server);
        });
    }
}

impl XdgForeignHandler for State {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.niri.xdg_foreign_state
    }
}

#[derive(Deserialize)]
struct LaunchHintFile {
    app_id: String,
    #[serde(default)]
    aliases: Vec<String>,
    origin: [f64; 2],
    #[serde(default)]
    icon_size: Option<f64>,
    #[serde(default)]
    shell_placeholder: bool,
    created: u64,
}

pub(crate) fn normalize_launch_app_id(id: &str) -> String {
    id.trim()
        .strip_suffix(".desktop")
        .unwrap_or(id.trim())
        .to_ascii_lowercase()
}

/// Maximum age of a launch hint, in milliseconds.
///
/// A cold start can take many seconds between the click and the first initial
/// configure, so the hint has to outlive the click; hints of launches that never
/// produced a window must not linger for later windows of the same app either.
const LAUNCH_HINT_MAX_AGE_MS: u64 = 30_000;

fn is_app_id_separator(byte: u8) -> bool {
    !byte.is_ascii_alphanumeric()
}

/// Whether `needle` appears in `haystack` as a whole app-id segment.
///
/// Reverse-DNS ids prefix the executable name (`org.gnome.Nautilus` for
/// `nautilus`), so either side may contain the other — but only between
/// separators. A plain substring test would let `code` claim `vscode`.
fn contains_app_id_segment(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    (0..=haystack.len() - needle.len()).any(|index| {
        haystack[index..].starts_with(needle)
            && index
                .checked_sub(1)
                .map(|i| haystack[i])
                .is_none_or(is_app_id_separator)
            && haystack
                .get(index + needle.len())
                .copied()
                .is_none_or(is_app_id_separator)
    })
}

/// Matches two normalized app ids, tolerating the spellings a desktop entry and
/// a Wayland `app_id` use for the same app.
fn launch_app_ids_match(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || contains_app_id_segment(a, b) || contains_app_id_segment(b, a)
}

fn hint_matches_app_id(hint: &LaunchHintFile, app_id: &str) -> bool {
    if app_id.is_empty() {
        return false;
    }
    let hint_id = normalize_launch_app_id(&hint.app_id);
    launch_app_ids_match(&hint_id, app_id)
        || hint
            .aliases
            .iter()
            .any(|alias| launch_app_ids_match(&normalize_launch_app_id(alias), app_id))
}

/// Index of the hint that belongs to the window that just asked for a launch
/// origin.
///
/// Only an app_id or alias match may claim a hint. Every other toplevel that
/// opens while a hint is fresh (background dialogs, portals, unrelated apps)
/// must not spend it, and there is no safe way to recognize an app_id-less
/// client as the launch target: a process started around the same time is not
/// the same thing as the process the shell spawned. Such a window can still use
/// the launch environment of its own process, and its app_id may arrive before
/// the first frame, where [`State::take_launch_hint`] is retried once with
/// `origin_only`.
///
/// Several launches of the same app can leave hints behind: a drawer launch
/// whose window never mapped keeps its shell-placeholder hint for up to 30 s,
/// and a Dock click right after writes a newer origin-only hint for the same
/// app_id. The window belongs to the newest launch, so the newest match must
/// win instead of whichever file the directory happens to return first;
/// otherwise the Dock click is turned into a shell placeholder card and the
/// launch animation never runs.
///
/// `origin_only` skips shell-placeholder hints: a card claimed after the first
/// frame cannot be revealed by its own surface anymore, so the window must not
/// be held for it.
fn select_launch_hint(
    candidates: &[(std::path::PathBuf, LaunchHintFile)],
    app_id: &str,
    origin_only: bool,
) -> Option<usize> {
    let mut newest: Option<usize> = None;

    for (index, (_, hint)) in candidates.iter().enumerate() {
        if origin_only && hint.shell_placeholder {
            continue;
        }
        if !hint_matches_app_id(hint, app_id) {
            continue;
        }
        if newest.is_none_or(|current: usize| hint.created > candidates[current].1.created) {
            newest = Some(index);
        }
    }

    newest
}

fn parse_placeholder_env(env: &[u8]) -> Option<PlaceholderLaunch> {
    let mut marked = false;
    let mut origin = None;
    let mut icon_size = None;
    let mut shell_placeholder = false;
    for entry in env.split(|b| *b == 0) {
        if entry == b"DMS_LAUNCH_PLACEHOLDER=1" {
            marked = true;
            shell_placeholder = true;
        } else if let Some(value) = entry.strip_prefix(b"DMS_LAUNCH_ORIGIN=") {
            if let Ok(text) = std::str::from_utf8(value) {
                let mut parts = text.split(',');
                if let (Some(x), Some(y)) = (parts.next(), parts.next()) {
                    if let (Ok(x), Ok(y)) = (x.trim().parse::<f64>(), y.trim().parse::<f64>()) {
                        if x.is_finite() && y.is_finite() {
                            marked = true;
                            origin = Some(Point::from((x, y)));
                        }
                    }
                }
            }
        } else if let Some(value) = entry.strip_prefix(b"DMS_LAUNCH_ICON_SIZE=") {
            if let Ok(text) = std::str::from_utf8(value) {
                if let Ok(size) = text.trim().parse::<f64>() {
                    if size.is_finite() && size > 0. {
                        icon_size = Some(size);
                    }
                }
            }
        }
    }
    marked.then_some(PlaceholderLaunch {
        origin,
        icon_size,
        shell_placeholder,
    })
}

/// Maximum number of ancestors walked when looking for the launch marker in
/// `/proc/<pid>/environ`. Wrappers and AppImages fork/exec the real app, and the environment
/// marker may only be present on an ancestor.
const MAX_LAUNCH_ENV_ANCESTORS: u32 = 8;

/// Parses the PPID field out of `/proc/<pid>/stat`.
///
/// The `comm` field can contain spaces and parentheses, so parse from the last `)`.
fn ppid_from_proc_stat(stat: &str) -> Option<u32> {
    let after_comm = stat.rsplit_once(')')?.1;
    // After `comm)` come: state, ppid, pgrp, ...
    after_comm.split_whitespace().nth(1)?.parse().ok()
}

/// Reads the launch marker from `pid` or up to [`MAX_LAUNCH_ENV_ANCESTORS`] ancestors.
fn placeholder_env_for_pid(mut pid: u32) -> Option<PlaceholderLaunch> {
    for _ in 0..MAX_LAUNCH_ENV_ANCESTORS {
        if let Ok(env) = std::fs::read(format!("/proc/{pid}/environ")) {
            if let Some(hint) = parse_placeholder_env(&env) {
                return Some(hint);
            }
        }

        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let ppid = ppid_from_proc_stat(&stat)?;
        if ppid == 0 || ppid == pid {
            break;
        }
        pid = ppid;
    }

    None
}

impl State {
    fn read_placeholder_launch(&mut self, surface: &WlSurface) -> Option<(PlaceholderLaunch, u32)> {
        let credentials = get_credentials_for_surface(surface)?;
        let pid = u32::try_from(credentials.pid).ok()?;

        // The compositor itself is never an app launched by the shell. This also keeps
        // in-process test clients (same PID, inheriting the session environment) from being
        // mistaken for placeholder-managed launches.
        if pid == std::process::id() {
            return None;
        }

        if self.niri.consumed_placeholder_pids.contains(&pid) {
            return None;
        }

        let mut hint = placeholder_env_for_pid(pid)?;
        // Spend the launch environment here rather than at the first frame: a
        // second toplevel of the same process must not animate from the same
        // click while the first one is still unmapped. If the first toplevel is
        // destroyed without mapping, `toplevel_destroyed` gives it back.
        self.niri.consumed_placeholder_pids.insert(pid);

        if hint.origin.is_none() {
            hint.origin = self.niri.last_pointer_press.get().and_then(|(pos, time)| {
                (time.elapsed() < std::time::Duration::from_secs(5)).then_some(pos)
            });
        }
        Some((hint, pid))
    }

    /// Claims the launch hint of `toplevel`'s app, if one is waiting.
    ///
    /// The shell writes one hint per launch. niri reads it at the first initial
    /// configure, when the app_id is already known for well-behaved clients, and
    /// retries at the first frame (`origin_only`) for an app_id that arrived
    /// late, so a slow launch still folds out of its icon.
    pub(crate) fn take_launch_hint(
        &self,
        app_id: &str,
        origin_only: bool,
    ) -> Option<PlaceholderLaunch> {
        let dir = self.niri.launch_hint_dir.as_ref()?;

        // Without an app_id the toplevel cannot be told apart from any other
        // window that opens while a hint is fresh, so it never takes one. Its
        // process environment can still carry the launch of the shell that
        // spawned it, and its app_id may still arrive before the first frame.
        if app_id.is_empty() {
            return None;
        }

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis() as u64;

        let mut candidates = Vec::new();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return None;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let Some(bytes) = std::fs::read(&path).ok() else {
                continue;
            };
            let Ok(hint) = serde_json::from_slice::<LaunchHintFile>(&bytes) else {
                let _ = std::fs::remove_file(&path);
                continue;
            };
            if now.saturating_sub(hint.created) > LAUNCH_HINT_MAX_AGE_MS {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            if !hint.origin.iter().all(|v| v.is_finite()) {
                continue;
            }
            candidates.push((path, hint));
        }

        // The window belongs to the newest launch of its app, not to whichever
        // hint the directory returns first. Hints of other launches are left
        // alone: an on-screen shell card still needs its own hold for the window
        // it is waiting for, and the shell withdraws its own hint when the card
        // ends. They simply expire after 30 s.
        let chosen = select_launch_hint(&candidates, app_id, origin_only)?;
        let (path, hint) = &candidates[chosen];

        // The hint is one-shot: the chosen window owns this launch origin, and
        // later windows of the app must not be morphed out of a click that was
        // not theirs.
        let _ = std::fs::remove_file(path);
        Some(PlaceholderLaunch {
            origin: Some(Point::from((hint.origin[0], hint.origin[1]))),
            icon_size: hint.icon_size.filter(|s| s.is_finite() && *s > 0.),
            shell_placeholder: hint.shell_placeholder,
        })
    }
}

impl State {
    pub fn send_initial_configure(&mut self, toplevel: &ToplevelSurface) {
        let _span = tracy_client::span!("State::send_initial_configure");

        let app_id = with_toplevel_role(toplevel, |role| {
            normalize_launch_app_id(role.app_id.as_deref().unwrap_or(""))
        });
        let launch_hint = self.take_launch_hint(&app_id, false);
        let Some(unmapped) = self.niri.unmapped_windows.get_mut(toplevel.wl_surface()) else {
            error!("window must be present in unmapped_windows in send_initial_configure()");
            return;
        };
        // A client that commits its app_id together with its first buffer still
        // has a chance at its launch origin, but only for a hint of its own app
        // and only for the origin (see `select_launch_hint`).
        unmapped.launch_hint_deferred = app_id.is_empty();
        if let Some(hint) = launch_hint {
            unmapped.placeholder_launch = Some(hint);
        }

        let config = self.niri.config.borrow();
        let rules = ResolvedWindowRules::compute(
            &config.window_rules,
            WindowRef::Unmapped(unmapped),
            self.niri.is_at_startup,
        );

        let shell_placeholder = unmapped
            .placeholder_launch
            .as_ref()
            .is_some_and(|p| p.shell_placeholder);
        let Unmapped { window, state, .. } = unmapped;

        let InitialConfigureState::NotConfigured {
            wants_fullscreen,
            wants_maximized,
        } = state
        else {
            error!("window must not be already configured in send_initial_configure()");
            return;
        };

        // Pick the target monitor. First, check if we had a workspace set in the window rules.
        let mon = rules
            .open_on_workspace
            .as_deref()
            .and_then(|name| self.niri.layout.monitor_for_workspace(name));

        // If not, check if we had an output set in the window rules.
        let mon = mon.or_else(|| {
            rules
                .open_on_output
                .iter()
                .find_map(|name| {
                    self.niri
                        .global_space
                        .outputs()
                        .find(|output| output_matches_name(output, name))
                })
                .and_then(|o| self.niri.layout.monitor_for_output(o))
        });

        // If not, check if the window requested one for fullscreen.
        let mon = mon.or_else(|| {
            wants_fullscreen
                .as_ref()
                .and_then(|x| x.as_ref())
                // The monitor might not exist if the output was disconnected.
                .and_then(|o| self.niri.layout.monitor_for_output(o))
        });

        // If not, check if this is a dialog with a parent, to place it next to the parent.
        let mon = mon.map(|mon| (mon, false)).or_else(|| {
            toplevel
                .parent()
                .and_then(|parent| self.niri.layout.find_window_and_output(&parent))
                .and_then(|(_win, output)| output)
                .and_then(|o| self.niri.layout.monitor_for_output(o))
                .map(|mon| (mon, true))
        });

        // If not, use the active monitor.
        let mon = mon.or_else(|| {
            self.niri
                .layout
                .active_monitor_ref()
                .map(|mon| (mon, false))
        });

        // If we're following the parent, don't set the target output, so that when the window is
        // mapped, it fetches the possibly changed parent's output again, and shows up there.
        let output = mon
            .filter(|(_, parent)| !parent)
            .map(|(mon, _)| mon.output().clone());
        let mon = mon.map(|(mon, _)| mon);

        let mut width = None;
        let mut floating_width = None;
        let mut height = None;
        let mut floating_height = None;
        let is_full_width = rules.open_maximized.unwrap_or(false);
        let is_floating = rules.compute_open_floating(toplevel);

        // Tell the surface the preferred size and bounds for its likely output.
        let ws = rules
            .open_on_workspace
            .as_deref()
            .and_then(|name| mon.map(|mon| mon.find_named_workspace(name)))
            .unwrap_or_else(|| {
                mon.map(|mon| mon.active_workspace_ref())
                    .or_else(|| self.niri.layout.active_workspace())
            });

        let mut is_pending_maximized = false;
        let mut is_pending_column_maximized = false;
        if let Some(ws) = ws {
            // Set a fullscreen and maximized state based on window request and window rule.
            // An explicit maximize-window-to-edges rule keeps the original to-edges behavior;
            // ordinary client maximize requests become full-width tiled columns.
            is_pending_maximized = rules.open_maximized_to_edges == Some(true);
            is_pending_column_maximized =
                *wants_maximized && rules.open_maximized_to_edges.is_none();

            if (wants_fullscreen.is_some() && rules.open_fullscreen.is_none())
                || rules.open_fullscreen == Some(true)
            {
                toplevel.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Fullscreen);
                });
            } else if is_pending_maximized || is_pending_column_maximized {
                toplevel.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Maximized);
                });
            }

            width = ws.resolve_default_width(rules.default_width, false);
            floating_width = ws.resolve_default_width(rules.default_width, true);
            height = ws.resolve_default_height(rules.default_height, false);
            floating_height = ws.resolve_default_height(rules.default_height, true);

            let configure_width = if is_floating && !is_pending_column_maximized {
                floating_width
            } else if is_full_width || is_pending_column_maximized {
                Some(PresetSize::Proportion(1.))
            } else {
                width
            };
            let configure_height = if is_floating && !is_pending_column_maximized {
                floating_height
            } else {
                height
            };
            ws.configure_new_window(
                window,
                configure_width,
                configure_height,
                is_floating,
                &rules,
                is_pending_column_maximized,
            );

            if shell_placeholder && toplevel.parent().is_none() {
                if let Some(size) = toplevel.with_pending_state(|state| state.size) {
                    if let Some(rect) = ws.preview_new_window_rect(
                        size.w as f64,
                        size.h as f64,
                        is_floating,
                        &rules,
                    ) {
                        let app_id = with_toplevel_role(toplevel, |role| {
                            role.app_id.clone().unwrap_or_default()
                        });
                        let output = mon
                            .map(|mon| mon.output().name().to_string())
                            .unwrap_or_default();
                        if let Some(ipc) = self.niri.ipc_server.as_ref() {
                            ipc.send_event(Event::WindowPending {
                                app_id,
                                workspace_id: ws.id().get(),
                                output,
                                tile_pos: [rect.loc.x, rect.loc.y],
                                tile_size: [rect.size.w, rect.size.h],
                            });
                        }
                    }
                }
            }
        }

        // Set the tiled state for the initial configure.
        update_tiled_state(toplevel, config.prefer_no_csd, rules.tiled_state);

        // Set the configured settings.
        *state = InitialConfigureState::Configured {
            rules,
            width,
            height,
            floating_width,
            floating_height,
            is_full_width,
            output,
            workspace_name: ws.and_then(|w| w.name().cloned()),
            is_pending_maximized,
            is_pending_column_maximized,
        };

        trace!(surface = %toplevel.wl_surface().id(), "sending initial configure");
        toplevel.send_configure();
    }

    pub fn queue_initial_configure(&self, toplevel: ToplevelSurface) {
        // Send the initial configure in an idle, in case the client sent some more info after the
        // initial commit.
        self.niri.event_loop.insert_idle(move |state| {
            if !toplevel.alive() {
                return;
            }

            if let Some(unmapped) = state.niri.unmapped_windows.get(toplevel.wl_surface()) {
                if unmapped.needs_initial_configure() {
                    state.send_initial_configure(&toplevel);
                }
            }
        });
    }

    /// Should be called on `WlSurface::commit`
    pub fn popups_handle_commit(&mut self, surface: &WlSurface) {
        self.niri.popups.commit(surface);

        if let Some(popup) = self.niri.popups.find_popup(surface) {
            popup_animation::ensure_popup(
                &popup,
                self.niri.clock.clone(),
                self.niri.config.borrow().animations.popup.0,
            );
            match popup {
                PopupKind::Xdg(ref popup) => {
                    if !popup.is_initial_configure_sent() {
                        if let Some(output) = self.output_for_popup(&PopupKind::Xdg(popup.clone()))
                        {
                            let scale = output.current_scale();
                            let transform = output.current_transform();
                            with_states(surface, |data| {
                                send_scale_transform(surface, data, scale, transform);
                            });
                        }
                        popup.send_configure().expect("initial configure failed");
                    }
                }
                // Input method popup can arbitrary change its geometry, so we need to unconstrain
                // it on commit.
                PopupKind::InputMethod(_) => {
                    self.unconstrain_popup(&popup);
                }
            }
        }
    }

    pub fn output_for_popup(&self, popup: &PopupKind) -> Option<&Output> {
        let root = find_popup_root_surface(popup).ok()?;
        self.niri.output_for_root(&root)
    }

    pub fn unconstrain_popup(&self, popup: &PopupKind) {
        let _span = tracy_client::span!("Niri::unconstrain_popup");

        // Popups with a NULL parent will get repositioned in their respective protocol handlers
        // (i.e. layer-shell).
        let Ok(root) = find_popup_root_surface(popup) else {
            return;
        };

        // Figure out if the root is a window or a layer surface.
        if let Some((mapped, _)) = self.niri.layout.find_window_and_output(&root) {
            self.unconstrain_window_popup(popup, &mapped.window);
        } else if let Some((layer_surface, output)) = self.niri.layout.outputs().find_map(|o| {
            let map = layer_map_for_output(o);
            let layer_surface = map.layer_for_surface(&root, WindowSurfaceType::TOPLEVEL)?;
            Some((layer_surface.clone(), o))
        }) {
            self.unconstrain_layer_shell_popup(popup, &layer_surface, output);
        } else if let Some(output) = self.niri.layout.outputs().find_map(|o| {
            let lock = self.niri.output_state[o].lock_surface.as_ref()?;
            (lock.wl_surface() == &root).then_some(o)
        }) {
            self.unconstrain_lock_popup(popup, output);
        }
    }

    fn unconstrain_window_popup(&self, popup: &PopupKind, window: &Window) {
        let ime = matches!(popup, PopupKind::InputMethod(_));

        // The target geometry for the positioner should be relative to its parent's geometry, so
        // we will compute that here.
        let mut target = self.niri.layout.popup_target_rect(window, ime);
        target.loc -= get_popup_toplevel_coords(popup).to_f64();

        let geo_off = window.geometry().loc.to_f64();

        // Don't add padding for IME popups; better to give them more space.
        self.position_popup_within_rect(popup, geo_off, target, !ime);
    }

    pub fn unconstrain_layer_shell_popup(
        &self,
        popup: &PopupKind,
        layer_surface: &LayerSurface,
        output: &Output,
    ) {
        let output_geo = self.niri.global_space.output_geometry(output).unwrap();
        let map = layer_map_for_output(output);
        let Some(layer_geo) = map.layer_geometry(layer_surface) else {
            return;
        };

        // The target geometry for the positioner should be relative to its parent's geometry, so
        // we will compute that here.
        let mut target = Rectangle::from_size(output_geo.size);

        // Background and bottom layer popups render below the top and the overlay layer, so let's
        // put them into the non-exclusive zone.
        //
        // FIXME: ideally this should use the "top and overlay layer" non-exclusive zone, but
        // Smithay only computes the "all layers" non-exclusive zone atm.
        //
        // FIXME: related to the above, top layer popups should use the "overlay layer"
        // non-exclusive zone.
        if matches!(layer_surface.layer(), Layer::Background | Layer::Bottom) {
            target = map.non_exclusive_zone();
        }

        target.loc -= layer_geo.loc;
        target.loc -= get_popup_toplevel_coords(popup);

        // Layer surfaces don't have geometry.
        let geo_off = Point::new(0., 0.);

        // Don't add padding to layer-shell popups. It's not really needed, and it's unexpected.
        self.position_popup_within_rect(popup, geo_off, target.to_f64(), false);
    }

    pub fn unconstrain_lock_popup(&self, popup: &PopupKind, output: &Output) {
        let output_geo = self.niri.global_space.output_geometry(output).unwrap();

        // The target geometry for the positioner should be relative to its parent's geometry, so
        // we will compute that here.
        let mut target = Rectangle::from_size(output_geo.size);

        target.loc -= get_popup_toplevel_coords(popup);

        // Lock surfaces don't have geometry.
        let geo_off = Point::new(0., 0.);

        // Don't add padding to lock popups.
        self.position_popup_within_rect(popup, geo_off, target.to_f64(), false);
    }

    fn position_popup_within_rect(
        &self,
        popup: &PopupKind,
        geo_off: Point<f64, Logical>,
        target: Rectangle<f64, Logical>,
        padding: bool,
    ) {
        match popup {
            PopupKind::Xdg(popup) => {
                popup.with_pending_state(|state| {
                    state.geometry = if padding {
                        unconstrain_with_padding(state.positioner, target)
                    } else {
                        state
                            .positioner
                            .get_unconstrained_geometry(target.to_i32_round())
                    };
                });
            }
            PopupKind::InputMethod(popup) => {
                // IME popups are positioned in surface-local coordinates, but target is in
                // geometry-relative coordinates.
                let mut target = target;
                target.loc += geo_off;

                let text_input_rectangle = popup.text_input_rectangle();
                let mut bbox =
                    utils::bbox_from_surface_tree(popup.wl_surface(), text_input_rectangle.loc)
                        .to_f64();

                // Position bbox horizontally first.
                let overflow_x = (bbox.loc.x + bbox.size.w) - (target.loc.x + target.size.w);
                if overflow_x > 0. {
                    bbox.loc.x -= overflow_x;
                }

                // Ensure that the popup starts within the target rect.
                bbox.loc.x = f64::max(bbox.loc.x, target.loc.x);

                // Try to position IME popup below the text input rectangle.
                let mut below = bbox;
                below.loc.y += f64::from(text_input_rectangle.size.h);

                let mut above = bbox;
                above.loc.y -= bbox.size.h;

                if target.loc.y + target.size.h >= below.loc.y + below.size.h {
                    popup.set_location(below.loc.to_i32_round());
                } else {
                    popup.set_location(above.loc.to_i32_round());
                }
            }
        }
    }

    pub fn update_reactive_popups(&self, window: &Window) {
        let _span = tracy_client::span!("Niri::update_reactive_popups");

        for (popup, _) in PopupManager::popups_for_surface(
            window.toplevel().expect("no x11 support").wl_surface(),
        ) {
            match &popup {
                xdg_popup @ PopupKind::Xdg(popup) => {
                    if popup.with_pending_state(|state| state.positioner.reactive) {
                        self.unconstrain_window_popup(xdg_popup, window);
                        if let Err(err) = popup.send_pending_configure() {
                            warn!("error re-configuring reactive popup: {err:?}");
                        }
                    }
                }
                PopupKind::InputMethod(_) => (),
            }
        }
    }

    pub fn update_window_rules(&mut self, toplevel: &ToplevelSurface) {
        let config = self.niri.config.borrow();
        let window_rules = &config.window_rules;

        if let Some(unmapped) = self.niri.unmapped_windows.get_mut(toplevel.wl_surface()) {
            let new_rules = ResolvedWindowRules::compute(
                window_rules,
                WindowRef::Unmapped(unmapped),
                self.niri.is_at_startup,
            );
            if let InitialConfigureState::Configured { rules, .. } = &mut unmapped.state {
                *rules = new_rules;
            }
        } else if let Some((mapped, output)) = self
            .niri
            .layout
            .find_managed_window_and_output_mut(toplevel.wl_surface())
        {
            if mapped.recompute_window_rules(window_rules, self.niri.is_at_startup) {
                drop(config);
                let output = output.cloned();
                let window = mapped.window.clone();
                self.niri.layout.update_window(&window, None);

                if let Some(output) = output {
                    self.niri.queue_redraw(&output);
                }
            }
        }
    }
}

fn unconstrain_with_padding(
    positioner: PositionerState,
    target: Rectangle<f64, Logical>,
) -> Rectangle<i32, Logical> {
    // Try unconstraining with a small padding first which looks nicer, then if it doesn't fit try
    // unconstraining without padding.
    const PADDING: f64 = 8.;

    let mut padded = target;
    if PADDING * 2. < padded.size.w {
        padded.loc.x += PADDING;
        padded.size.w -= PADDING * 2.;
    }
    if PADDING * 2. < padded.size.h {
        padded.loc.y += PADDING;
        padded.size.h -= PADDING * 2.;
    }

    // No padding, so just unconstrain with the original target.
    if padded == target {
        return positioner.get_unconstrained_geometry(target.to_i32_round());
    }

    // Do not try to resize to fit the padded target rectangle.
    let mut no_resize = positioner;
    no_resize
        .constraint_adjustment
        .remove(ConstraintAdjustment::ResizeX);
    no_resize
        .constraint_adjustment
        .remove(ConstraintAdjustment::ResizeY);

    let geo = no_resize.get_unconstrained_geometry(padded.to_i32_round());
    if padded.contains_rect(geo.to_f64()) {
        return geo;
    }

    // Could not unconstrain into the padded target, so resort to the regular one.
    positioner.get_unconstrained_geometry(target.to_i32_round())
}

pub fn add_mapped_toplevel_pre_commit_hook(toplevel: &ToplevelSurface) -> HookId {
    add_pre_commit_hook::<State, _>(toplevel.wl_surface(), move |state, _dh, surface| {
        let _span = tracy_client::span!("mapped toplevel pre-commit");
        let span =
            trace_span!("toplevel pre-commit", surface = %surface.id(), serial = Empty).entered();

        let Some((mapped, output)) = state
            .niri
            .layout
            .find_managed_window_and_output_mut(surface)
        else {
            error!("pre-commit hook for mapped surfaces must be removed upon unmapping");
            return;
        };

        let (got_unmapped, dmabuf, commit_serial) = with_states(surface, |states| {
            let (got_unmapped, dmabuf) = {
                let mut guard = states.cached_state.get::<SurfaceAttributes>();
                match guard.pending().buffer.as_ref() {
                    Some(BufferAssignment::NewBuffer(buffer)) => {
                        let dmabuf = get_dmabuf(buffer).cloned().ok();
                        (false, dmabuf)
                    }
                    Some(BufferAssignment::Removed) => (true, None),
                    None => (false, None),
                }
            };

            let role = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap();
            let serial = role.last_acked.as_ref().map(|c| c.serial);

            (got_unmapped, dmabuf, serial)
        });

        let mut transaction_for_dmabuf = None;
        let mut animate = false;
        if let Some(serial) = commit_serial {
            if !span.is_disabled() {
                span.record("serial", format!("{serial:?}"));
            }

            // trace!("taking pending transaction");
            if let Some(transaction) = mapped.take_pending_transaction(serial) {
                // Transaction can be already completed if it ran past the deadline.
                let disable = state.niri.config.borrow().debug.disable_transactions;
                if !transaction.is_completed() && !disable {
                    // Register the deadline even if this is the last pending, since dmabuf
                    // rendering can still run over the deadline.
                    transaction.register_deadline_timer(&state.niri.event_loop);

                    let is_last = transaction.is_last();

                    // If this is the last transaction, we don't need to add a separate
                    // notification, because the transaction will complete in our dmabuf blocker
                    // callback, which already calls blocker_cleared(), or by the end of this
                    // function, in which case there would be no blocker in the first place.
                    if !is_last {
                        // Waiting for some other surface; register a notification and add a
                        // transaction blocker.
                        if let Some(client) = surface.client() {
                            transaction.add_notification(
                                state.niri.blocker_cleared_tx.clone(),
                                client.clone(),
                            );
                            add_blocker(surface, transaction.blocker());
                        }
                    }

                    // Delay dropping (and completing) the transaction until the dmabuf is ready.
                    // If there's no dmabuf, this will be dropped by the end of this pre-commit
                    // hook.
                    transaction_for_dmabuf = Some(transaction);
                }
            }

            animate = mapped.should_animate_commit(serial);
        } else if !got_unmapped {
            error!("commit on a mapped surface without a configured serial");
        };

        if let Some((blocker, source)) =
            dmabuf.and_then(|dmabuf| dmabuf.generate_blocker(Interest::READ).ok())
        {
            if let Some(client) = surface.client() {
                let res = state
                    .niri
                    .event_loop
                    .insert_source(source, move |_, _, state| {
                        // This surface is now ready for the transaction.
                        drop(transaction_for_dmabuf.take());

                        let display_handle = state.niri.display_handle.clone();
                        state
                            .client_compositor_state(&client)
                            .blocker_cleared(state, &display_handle);

                        Ok(())
                    });
                if res.is_ok() {
                    add_blocker(surface, blocker);
                    trace!("added dmabuf blocker");
                }
            }
        }

        let window = mapped.window.clone();
        if mapped.is_minimized() {
            return;
        }
        if got_unmapped {
            let output = output.cloned();
            state.store_unmap_snapshot(&window, output.as_ref());
        } else {
            if animate {
                state.backend.with_primary_renderer(|renderer| {
                    mapped.store_animation_snapshot(renderer);
                });
            }

            // The toplevel remains mapped; clear any stored unmap snapshot.
            state.niri.layout.clear_unmap_snapshot(&window);
        }
    })
}

/// Pointer grab for an xdg_popup that keeps the popup alive while the user
/// interacts with an explicitly trusted local input layer (on-screen keyboard).
///
/// Everything else follows Smithay's [`PopupPointerGrab`]: pressing outside the
/// popup client still dismisses it, and the grab still ends when the popup ends.
struct TrustedInputPopupPointerGrab {
    inner: PopupPointerGrab<State>,
    popup_grab: PopupGrab<State>,
}

impl TrustedInputPopupPointerGrab {
    fn new(grab: &PopupGrab<State>) -> Self {
        Self {
            inner: PopupPointerGrab::new(grab),
            popup_grab: grab.clone(),
        }
    }
}

impl PointerGrab<State> for TrustedInputPopupPointerGrab {
    fn motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        if focus
            .as_ref()
            .is_some_and(|(surface, _)| data.niri.is_trusted_input_surface(surface))
        {
            // Let the trusted keyboard receive real pointer motion/clicks while the
            // popup grab stays active and the app keeps its focus.
            handle.motion(data, focus, event);
        } else {
            self.inner.motion(data, handle, focus, event);
        }
    }

    fn relative_motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        self.inner.relative_motion(data, handle, focus, event);
    }

    fn button(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &ButtonEvent,
    ) {
        if !self.popup_grab.has_ended() {
            let location = handle.current_location();
            let trusted = data
                .niri
                .contents_under(location)
                .surface
                .filter(|(surface, _)| data.niri.is_trusted_input_surface(surface));
            if let Some((surface, origin)) = trusted {
                let already_focused = handle
                    .current_focus()
                    .is_some_and(|(focused, _)| focused == surface);
                if !already_focused {
                    handle.motion(
                        data,
                        Some((surface, origin)),
                        &MotionEvent {
                            location,
                            serial: event.serial,
                            time: event.time,
                        },
                    );
                }
                handle.button(data, event);
                return;
            }
        }
        self.inner.button(data, handle, event);
    }

    fn axis(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        details: AxisFrame,
    ) {
        self.inner.axis(data, handle, details);
    }

    fn frame(&mut self, data: &mut State, handle: &mut PointerInnerHandle<'_, State>) {
        self.inner.frame(data, handle);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureSwipeBeginEvent,
    ) {
        self.inner.gesture_swipe_begin(data, handle, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureSwipeUpdateEvent,
    ) {
        self.inner.gesture_swipe_update(data, handle, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureSwipeEndEvent,
    ) {
        self.inner.gesture_swipe_end(data, handle, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GesturePinchBeginEvent,
    ) {
        self.inner.gesture_pinch_begin(data, handle, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GesturePinchUpdateEvent,
    ) {
        self.inner.gesture_pinch_update(data, handle, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GesturePinchEndEvent,
    ) {
        self.inner.gesture_pinch_end(data, handle, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureHoldBeginEvent,
    ) {
        self.inner.gesture_hold_begin(data, handle, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureHoldEndEvent,
    ) {
        self.inner.gesture_hold_end(data, handle, event);
    }

    fn start_data(&self) -> &PointerGrabStartData<State> {
        self.inner.start_data()
    }

    fn unset(&mut self, data: &mut State) {
        self.inner.unset(data);
    }
}

#[cfg(test)]
mod placeholder_tests {
    use super::*;

    #[test]
    fn ppid_parser_handles_spaces_and_parentheses_in_comm() {
        assert_eq!(
            super::ppid_from_proc_stat("1234 (niri (dev)) S 5678 1 5678 0 -1"),
            Some(5678)
        );
        assert_eq!(
            super::ppid_from_proc_stat("1 (systemd) S 0 1 1 0 -1"),
            Some(0)
        );
        assert_eq!(super::ppid_from_proc_stat("not a stat line"), None);
    }

    #[test]
    fn parses_launch_placeholder_env() {
        let env = b"FOO=1\0DMS_LAUNCH_PLACEHOLDER=1\0DMS_LAUNCH_ORIGIN=100.5,500\0";
        let hint = parse_placeholder_env(env).expect("marker");
        assert_eq!(hint.origin, Some(Point::from((100.5, 500.))));

        let no_origin = parse_placeholder_env(b"DMS_LAUNCH_PLACEHOLDER=1\0").expect("marker");
        assert_eq!(no_origin.origin, None);

        assert!(parse_placeholder_env(b"OTHER=1\0").is_none());
    }

    fn hint(app_id: &str, created: u64, shell_placeholder: bool) -> LaunchHintFile {
        LaunchHintFile {
            app_id: app_id.to_owned(),
            aliases: Vec::new(),
            origin: [100., 900.],
            icon_size: Some(32.),
            shell_placeholder,
            created,
        }
    }

    fn candidates(hints: &[(&str, u64, bool)]) -> Vec<(std::path::PathBuf, LaunchHintFile)> {
        hints
            .iter()
            .enumerate()
            .map(|(i, (app_id, created, placeholder))| {
                (
                    std::path::PathBuf::from(format!("/launch-hints/{i}.json")),
                    hint(app_id, *created, *placeholder),
                )
            })
            .collect()
    }

    /// Selects for a window with an app_id; the caller's app_id is the only
    /// identity niri has, so no clock or process check is involved.
    fn select_by_app_id(c: &[(std::path::PathBuf, LaunchHintFile)], app_id: &str) -> Option<usize> {
        select_launch_hint(c, app_id, false)
    }

    #[test]
    fn newest_hint_wins_over_a_stale_drawer_placeholder() {
        // A drawer launch whose window never mapped left its shell-placeholder
        // hint behind; a Dock click then wrote an origin-only hint for the same
        // app. Whichever order the directory lists them in, the window belongs
        // to the Dock click, so the genie must run instead of a placeholder card.
        let stale_first = candidates(&[("kitty", 1_000, true), ("kitty", 5_000, false)]);
        let chosen = select_by_app_id(&stale_first, "kitty").unwrap();
        assert_eq!(chosen, 1);
        assert!(!stale_first[chosen].1.shell_placeholder);

        let stale_last = candidates(&[("kitty", 5_000, false), ("kitty", 1_000, true)]);
        let chosen = select_by_app_id(&stale_last, "kitty").unwrap();
        assert_eq!(chosen, 0);
        assert_eq!(stale_last[chosen].1.origin, [100., 900.]);

        // Ids differ only by normalization; the same rule applies.
        let mixed = candidates(&[("Kitty.desktop", 1_000, true), ("kitty", 5_000, false)]);
        assert_eq!(select_by_app_id(&mixed, "kitty"), Some(1));
    }

    #[test]
    fn newest_launch_wins_even_when_it_is_the_drawer() {
        // Dock click first, drawer launch second: the window that maps now is the
        // drawer's, so its placeholder hint is the right one. Both hints stay on
        // disk, since the other launch may still be waiting for its own window.
        let c = candidates(&[("kitty", 1_000, false), ("kitty", 5_000, true)]);
        let chosen = select_by_app_id(&c, "kitty").unwrap();
        assert_eq!(chosen, 1);
        assert!(c[chosen].1.shell_placeholder);
        // The older launch is still selectable for the next window of the app.
        let rest = candidates(&[("kitty", 1_000, false)]);
        assert_eq!(select_by_app_id(&rest, "kitty"), Some(0));
    }

    #[test]
    fn hints_for_other_apps_are_never_consumed() {
        let c = candidates(&[("firefox", 1_000, false), ("firefox", 9_000, false)]);
        assert_eq!(select_by_app_id(&c, "kitty"), None);
        // A window that has not committed an app_id cannot be told apart from
        // any other window, so it never takes a hint at all.
        assert_eq!(select_launch_hint(&c, "", false), None);
        assert_eq!(select_launch_hint(&c, "", true), None);
    }

    #[test]
    fn origin_only_retry_skips_shell_placeholder_hints() {
        // The late-app_id retry runs when the window is about to map; a card
        // claimed that late could not be revealed by its own surface anymore.
        let card = candidates(&[("wechat", 9_000, true)]);
        assert_eq!(select_launch_hint(&card, "wechat", false), Some(0));
        assert_eq!(select_launch_hint(&card, "wechat", true), None);

        let origin = candidates(&[("wechat", 9_000, false)]);
        assert_eq!(select_launch_hint(&origin, "wechat", true), Some(0));
    }

    #[test]
    fn alias_hints_still_match_when_the_ids_differ() {
        let mut nautilus = hint("org.gnome.Nautilus", 2_000, false);
        nautilus.aliases = vec!["nautilus".to_owned()];
        let c = vec![(std::path::PathBuf::from("/h.json"), nautilus)];
        assert_eq!(select_by_app_id(&c, "nautilus"), Some(0));
    }

    #[test]
    fn app_id_matching_requires_segment_boundaries() {
        // A bare substring must not let an unrelated app claim the hint:
        // `vscode` contains `code`, but those are different apps.
        let c = candidates(&[("code", 1_000, false)]);
        assert_eq!(select_by_app_id(&c, "vscode"), None);
        let c = candidates(&[("vscode", 1_000, false)]);
        assert_eq!(select_by_app_id(&c, "code"), None);

        // Reverse-DNS ids name the executable as one of their segments.
        let c = candidates(&[("org.gnome.Nautilus", 1_000, false)]);
        assert_eq!(select_by_app_id(&c, "nautilus"), Some(0));
        let c = candidates(&[("nautilus", 1_000, false)]);
        assert_eq!(select_by_app_id(&c, "org.gnome.nautilus"), Some(0));

        // A dash-delimited spelling of the same app still matches.
        let c = candidates(&[("code", 1_000, false)]);
        assert_eq!(select_by_app_id(&c, "code-url-handler"), Some(0));

        // Aliases go through the same matcher.
        let mut entry = hint("org.gnome.Software", 1_000, false);
        entry.aliases = vec!["gnome-software".to_owned()];
        let c = vec![(std::path::PathBuf::from("/h.json"), entry)];
        assert_eq!(select_by_app_id(&c, "gnome-software"), Some(0));
        // A whole segment matches even inside a reverse-DNS id, exactly like the
        // shell's matcher; a fragment of a segment does not.
        assert_eq!(select_by_app_id(&c, "software"), Some(0));
        assert_eq!(select_by_app_id(&c, "soft"), None);

        // A client may report a non-ASCII app_id; matching must not split one.
        assert!(launch_app_ids_match("café", "café"));
        assert!(!launch_app_ids_match("café", "fé"));
    }
}
