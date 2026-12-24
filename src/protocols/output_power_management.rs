use std::collections::HashMap;

use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::output_power_management::v1::server::{
    zwlr_output_power_manager_v1::{self, ZwlrOutputPowerManagerV1},
    zwlr_output_power_v1::{self, ZwlrOutputPowerV1},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};
use smithay::wayland::{Dispatch2, GlobalDispatch2};

use crate::protocols::EmptyData;

const VERSION: u32 = 1;

pub struct OutputPowerManagerState {
    // One handle per bound power object, so we can tell every client when the
    // host powers all outputs off or back on.
    controls: HashMap<ZwlrOutputPowerV1, Output>,
}

pub struct OutputPowerManagerGlobalData {
    filter: Box<dyn for<'c> Fn(&'c Client) -> bool + Send + Sync>,
}

pub trait OutputPowerManagementHandler {
    fn output_power_manager_state(&mut self) -> &mut OutputPowerManagerState;

    /// Whether `output` still exists and is powered; `None` if it is gone.
    fn output_power_state(&self, output: &Output) -> Option<bool>;

    /// Power all monitors to match one client's request. Niri's monitor power
    /// is global; the caller updates every client from `notify_power`.
    fn set_output_power(&mut self, output: &Output, powered: bool);
}

pub struct OutputPowerData {
    output: Option<Output>,
}

fn power_mode(powered: bool) -> zwlr_output_power_v1::Mode {
    if powered {
        zwlr_output_power_v1::Mode::On
    } else {
        zwlr_output_power_v1::Mode::Off
    }
}

impl OutputPowerManagerState {
    pub fn new<D, F>(display: &DisplayHandle, filter: F) -> Self
    where
        D: GlobalDispatch<ZwlrOutputPowerManagerV1, OutputPowerManagerGlobalData>,
        D: Dispatch<ZwlrOutputPowerV1, OutputPowerData>,
        D: 'static,
        F: for<'c> Fn(&'c Client) -> bool + Send + Sync + 'static,
    {
        let global_data = OutputPowerManagerGlobalData {
            filter: Box::new(filter),
        };
        display.create_global::<D, ZwlrOutputPowerManagerV1, _>(VERSION, global_data);

        Self {
            controls: HashMap::new(),
        }
    }

    pub fn notify_power(&mut self, powered: bool) {
        let mode = power_mode(powered);
        for control in self.controls.keys() {
            control.mode(mode);
        }
    }

    pub fn output_removed(&mut self, output: &Output) {
        self.controls.retain(|control, control_output| {
            if control_output == output {
                control.failed();
                false
            } else {
                true
            }
        });
    }
}

impl<D> GlobalDispatch2<ZwlrOutputPowerManagerV1, D> for OutputPowerManagerGlobalData
where
    D: Dispatch<ZwlrOutputPowerManagerV1, EmptyData>,
    D: Dispatch<ZwlrOutputPowerV1, OutputPowerData>,
    D: OutputPowerManagementHandler,
    D: 'static,
{
    fn bind(
        &self,
        _state: &mut D,
        _handle: &DisplayHandle,
        _client: &Client,
        manager: New<ZwlrOutputPowerManagerV1>,
        data_init: &mut DataInit<'_, D>,
    ) {
        data_init.init(manager, EmptyData);
    }

    fn can_view(&self, client: &Client) -> bool {
        (self.filter)(client)
    }
}

impl<D> Dispatch2<ZwlrOutputPowerManagerV1, D> for EmptyData
where
    D: Dispatch<ZwlrOutputPowerV1, OutputPowerData>,
    D: OutputPowerManagementHandler,
    D: 'static,
{
    fn request(
        &self,
        state: &mut D,
        _client: &Client,
        _manager: &ZwlrOutputPowerManagerV1,
        request: zwlr_output_power_manager_v1::Request,
        _display: &DisplayHandle,
        data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            zwlr_output_power_manager_v1::Request::GetOutputPower { id, output } => {
                let output = Output::from_resource(&output);
                let powered = output
                    .as_ref()
                    .and_then(|output| state.output_power_state(output));
                let control = data_init.init(
                    id,
                    OutputPowerData {
                        output: output.clone(),
                    },
                );
                match (output, powered) {
                    (Some(output), Some(powered)) => {
                        control.mode(power_mode(powered));
                        state
                            .output_power_manager_state()
                            .controls
                            .insert(control, output);
                    }
                    _ => control.failed(),
                }
            }
            zwlr_output_power_manager_v1::Request::Destroy => (),
            _ => unreachable!(),
        }
    }
}

impl<D> Dispatch2<ZwlrOutputPowerV1, D> for OutputPowerData
where
    D: OutputPowerManagementHandler,
    D: 'static,
{
    fn request(
        &self,
        state: &mut D,
        _client: &Client,
        resource: &ZwlrOutputPowerV1,
        request: zwlr_output_power_v1::Request,
        _display: &DisplayHandle,
        _data_init: &mut DataInit<'_, D>,
    ) {
        match request {
            zwlr_output_power_v1::Request::SetMode { mode } => {
                let Some(output) = self.output.as_ref() else {
                    return;
                };
                let powered = match mode {
                    WEnum::Value(zwlr_output_power_v1::Mode::On) => true,
                    WEnum::Value(zwlr_output_power_v1::Mode::Off) => false,
                    _ => {
                        resource.post_error(
                            zwlr_output_power_v1::Error::InvalidMode,
                            "unknown output power mode",
                        );
                        return;
                    }
                };
                match state.output_power_state(output) {
                    Some(current) if current == powered => (),
                    Some(_) => state.set_output_power(output, powered),
                    None => {
                        resource.failed();
                        state.output_power_manager_state().controls.remove(resource);
                    }
                }
            }
            zwlr_output_power_v1::Request::Destroy => (),
            _ => unreachable!(),
        }
    }

    fn destroyed(&self, state: &mut D, _client: ClientId, resource: &ZwlrOutputPowerV1) {
        state.output_power_manager_state().controls.remove(resource);
    }
}
