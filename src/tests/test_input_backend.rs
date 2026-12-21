use smithay::backend::input::{
    AbsolutePositionEvent, ButtonState, Device, DeviceCapability, Event, InputBackend, InputTime,
    KeyState, KeyboardKeyEvent, Keycode, MouseButton, PointerButtonEvent, PointerMotionEvent,
    TouchCancelEvent, TouchDownEvent, TouchEvent, TouchFrameEvent, TouchMotionEvent, TouchSlot,
    TouchUpEvent, UnusedEvent,
};
use smithay::output::Output;
use smithay::utils::{Logical, Point};

use crate::input::backend_ext::NiriInputDevice;

pub struct TestInputBackend;

#[derive(PartialEq, Eq, Hash)]
pub struct TestInputDevice;

pub struct TestKeyboardKeyEvent {
    pub time: InputTime,
    pub code: Keycode,
    pub state: KeyState,
    pub count: u32,
}

impl InputBackend for TestInputBackend {
    type Device = TestInputDevice;

    type KeyboardKeyEvent = TestKeyboardKeyEvent;
    type PointerAxisEvent = UnusedEvent;
    type PointerButtonEvent = TestPointerButtonEvent;
    type PointerMotionEvent = TestPointerMotionEvent;
    type PointerMotionAbsoluteEvent = UnusedEvent;

    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;

    type TouchDownEvent = TestTouchDownEvent;
    type TouchUpEvent = TestTouchUpEvent;
    type TouchMotionEvent = TestTouchMotionEvent;
    type TouchCancelEvent = TestTouchCancelEvent;
    type TouchFrameEvent = TestTouchFrameEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type TabletPadButtonEvent = UnusedEvent;
    type TabletPadRingEvent = UnusedEvent;
    type TabletPadStripEvent = UnusedEvent;

    type SwitchToggleEvent = UnusedEvent;

    type SpecialEvent = UnusedEvent;
}

impl Device for TestInputDevice {
    fn id(&self) -> String {
        String::from("test")
    }

    fn name(&self) -> String {
        String::from("test input device")
    }

    fn has_capability(&self, capability: DeviceCapability) -> bool {
        matches!(capability, DeviceCapability::Keyboard)
    }

    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }

    fn syspath(&self) -> Option<std::path::PathBuf> {
        None
    }
}

impl NiriInputDevice for TestInputDevice {
    fn output(&self, _state: &crate::niri::State) -> Option<Output> {
        None
    }
}

impl Event<TestInputBackend> for TestKeyboardKeyEvent {
    fn time(&self) -> InputTime {
        self.time
    }

    fn device(&self) -> <TestInputBackend as InputBackend>::Device {
        TestInputDevice
    }
}

impl KeyboardKeyEvent<TestInputBackend> for TestKeyboardKeyEvent {
    fn key_code(&self) -> Keycode {
        self.code
    }

    fn state(&self) -> KeyState {
        self.state
    }

    fn count(&self) -> u32 {
        self.count
    }
}

pub struct TestPointerButtonEvent {
    pub time: InputTime,
    pub button: MouseButton,
    pub state: ButtonState,
}

impl Event<TestInputBackend> for TestPointerButtonEvent {
    fn time(&self) -> InputTime {
        self.time
    }

    fn device(&self) -> <TestInputBackend as InputBackend>::Device {
        TestInputDevice
    }
}

impl PointerButtonEvent<TestInputBackend> for TestPointerButtonEvent {
    fn button(&self) -> Option<MouseButton> {
        Some(self.button)
    }

    fn button_code(&self) -> u32 {
        match self.button {
            MouseButton::Left => 0x110,
            MouseButton::Right => 0x111,
            MouseButton::Middle => 0x112,
            _ => 0x113,
        }
    }

    fn state(&self) -> ButtonState {
        self.state
    }
}

pub struct TestPointerMotionEvent {
    pub time: InputTime,
    pub delta: Point<f64, Logical>,
}

impl Event<TestInputBackend> for TestPointerMotionEvent {
    fn time(&self) -> InputTime {
        self.time
    }

    fn device(&self) -> <TestInputBackend as InputBackend>::Device {
        TestInputDevice
    }
}

impl PointerMotionEvent<TestInputBackend> for TestPointerMotionEvent {
    fn delta_x(&self) -> f64 {
        self.delta.x
    }

    fn delta_y(&self) -> f64 {
        self.delta.y
    }

    fn delta_x_unaccel(&self) -> f64 {
        self.delta.x
    }

    fn delta_y_unaccel(&self) -> f64 {
        self.delta.y
    }
}

pub struct TestTouchDownEvent {
    pub time: InputTime,
    pub slot: TouchSlot,
    pub location: Point<f64, Logical>,
}

impl Event<TestInputBackend> for TestTouchDownEvent {
    fn time(&self) -> InputTime {
        self.time
    }

    fn device(&self) -> <TestInputBackend as InputBackend>::Device {
        TestInputDevice
    }
}

impl AbsolutePositionEvent<TestInputBackend> for TestTouchDownEvent {
    fn x(&self) -> f64 {
        self.location.x
    }

    fn y(&self) -> f64 {
        self.location.y
    }

    fn x_transformed(&self, _width: i32) -> f64 {
        self.location.x
    }

    fn y_transformed(&self, _height: i32) -> f64 {
        self.location.y
    }
}

impl TouchEvent<TestInputBackend> for TestTouchDownEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl TouchDownEvent<TestInputBackend> for TestTouchDownEvent {}

pub struct TestTouchMotionEvent {
    pub time: InputTime,
    pub slot: TouchSlot,
    pub location: Point<f64, Logical>,
}

impl Event<TestInputBackend> for TestTouchMotionEvent {
    fn time(&self) -> InputTime {
        self.time
    }

    fn device(&self) -> <TestInputBackend as InputBackend>::Device {
        TestInputDevice
    }
}

impl AbsolutePositionEvent<TestInputBackend> for TestTouchMotionEvent {
    fn x(&self) -> f64 {
        self.location.x
    }

    fn y(&self) -> f64 {
        self.location.y
    }

    fn x_transformed(&self, _width: i32) -> f64 {
        self.location.x
    }

    fn y_transformed(&self, _height: i32) -> f64 {
        self.location.y
    }
}

impl TouchEvent<TestInputBackend> for TestTouchMotionEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl TouchMotionEvent<TestInputBackend> for TestTouchMotionEvent {}

pub struct TestTouchUpEvent {
    pub time: InputTime,
    pub slot: TouchSlot,
}

impl Event<TestInputBackend> for TestTouchUpEvent {
    fn time(&self) -> InputTime {
        self.time
    }

    fn device(&self) -> <TestInputBackend as InputBackend>::Device {
        TestInputDevice
    }
}

impl TouchEvent<TestInputBackend> for TestTouchUpEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl TouchUpEvent<TestInputBackend> for TestTouchUpEvent {}

pub struct TestTouchCancelEvent {
    pub time: InputTime,
    pub slot: TouchSlot,
}

impl Event<TestInputBackend> for TestTouchCancelEvent {
    fn time(&self) -> InputTime {
        self.time
    }

    fn device(&self) -> <TestInputBackend as InputBackend>::Device {
        TestInputDevice
    }
}

impl TouchEvent<TestInputBackend> for TestTouchCancelEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl TouchCancelEvent<TestInputBackend> for TestTouchCancelEvent {}

pub struct TestTouchFrameEvent {
    pub time: InputTime,
}

impl Event<TestInputBackend> for TestTouchFrameEvent {
    fn time(&self) -> InputTime {
        self.time
    }

    fn device(&self) -> <TestInputBackend as InputBackend>::Device {
        TestInputDevice
    }
}

impl TouchFrameEvent<TestInputBackend> for TestTouchFrameEvent {}
