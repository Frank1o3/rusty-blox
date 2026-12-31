//! Pointer ownership and input routing are intentionally separate. This
//! module contains the platform-independent state transitions and cursor math;
//! `app.rs` applies the resulting capture actions through Winit.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PointerOwnership {
    Free,
    Captured,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InputRoutingMode {
    CameraLook,
    VirtualUiPointer,
    FreePointer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HostCursorVisibility {
    Visible,
    Hidden,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AppliedPointerCapture {
    None,
    Locked,
    Confined,
    Unknown,
}

impl AppliedPointerCapture {
    pub(crate) fn is_active(self) -> bool {
        matches!(self, Self::Locked | Self::Confined)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaptureAction {
    Acquire,
    Release,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PointerBackend {
    Wayland,
    X11,
    Other,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MouseAcceleration {
    Unaccelerated,
    SystemAccelerated,
}

pub(crate) fn diagnostics_enabled_by_environment() -> bool {
    std::env::var("RUSTY_BLOX_INPUT_TRACE")
        .ok()
        .is_some_and(|value| !value.is_empty() && value != "0")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MotionSource {
    RelativeUnaccelerated,
    RelativeUnacceleratedFallback,
    CursorMovedAccelerated,
    AbsolutePointer,
}

pub(crate) struct InputState {
    focused: bool,
    game_requests_capture: bool,
    textbox_focused: bool,
    desired_ownership: PointerOwnership,
    applied_capture: AppliedPointerCapture,
    routing: InputRoutingMode,
    cursor_visibility: HostCursorVisibility,
    capture_attempted: bool,
    absolute_cursor: (f64, f64),
    virtual_cursor: (f64, f64),
    window_size: (f64, f64),
    virtual_cursor_initialized: bool,
    relative_motion_seen: bool,
    acquisition_count: u64,
    release_count: u64,
}

impl InputState {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        let window_size = (width.max(1) as f64, height.max(1) as f64);
        Self {
            focused: false,
            game_requests_capture: false,
            textbox_focused: false,
            desired_ownership: PointerOwnership::Free,
            applied_capture: AppliedPointerCapture::None,
            routing: InputRoutingMode::FreePointer,
            cursor_visibility: HostCursorVisibility::Visible,
            capture_attempted: false,
            absolute_cursor: (window_size.0 / 2.0, window_size.1 / 2.0),
            virtual_cursor: (window_size.0 / 2.0, window_size.1 / 2.0),
            window_size,
            virtual_cursor_initialized: false,
            relative_motion_seen: false,
            acquisition_count: 0,
            release_count: 0,
        }
    }

    pub(crate) fn set_window_size(&mut self, width: u32, height: u32) {
        self.window_size = (width.max(1) as f64, height.max(1) as f64);
        self.absolute_cursor = self.clamp_virtual_cursor(self.absolute_cursor);
        self.virtual_cursor = self.clamp_virtual_cursor(self.virtual_cursor);
    }

    pub(crate) fn set_absolute_cursor(&mut self, position: (f64, f64)) {
        self.absolute_cursor = self.clamp_virtual_cursor(position);
    }

    pub(crate) fn set_game_capture_request(&mut self, requested: bool) {
        self.game_requests_capture = requested;
        self.refresh_desired_state();
    }

    pub(crate) fn set_focus(&mut self, focused: bool) {
        let changed = self.focused != focused;
        self.focused = focused;
        self.refresh_desired_state();
        if changed
            && self.desired_ownership == PointerOwnership::Free
            && self.applied_capture == AppliedPointerCapture::Unknown
        {
            self.capture_attempted = false;
        }
    }

    pub(crate) fn set_textbox_focus(&mut self, focused: bool) {
        self.textbox_focused = focused;
        self.refresh_routing();
        self.refresh_cursor_visibility();
    }

    fn refresh_desired_state(&mut self) {
        let desired = if self.focused && self.game_requests_capture {
            PointerOwnership::Captured
        } else {
            PointerOwnership::Free
        };
        if desired != self.desired_ownership {
            self.desired_ownership = desired;
            self.capture_attempted = false;
        }
        self.refresh_routing();
        self.refresh_cursor_visibility();
    }

    fn refresh_routing(&mut self) {
        self.routing = if self.desired_ownership == PointerOwnership::Free {
            InputRoutingMode::FreePointer
        } else if self.textbox_focused {
            InputRoutingMode::VirtualUiPointer
        } else {
            InputRoutingMode::CameraLook
        };
    }

    fn refresh_cursor_visibility(&mut self) {
        self.cursor_visibility =
            if self.routing == InputRoutingMode::FreePointer || !self.applied_capture.is_active() {
                HostCursorVisibility::Visible
            } else {
                HostCursorVisibility::Hidden
            };
    }

    /// Return at most one OS capture operation for each desired ownership
    /// transition. A failed operation is not retried by the regular input
    /// pump; focus or a new game request creates a new transition.
    pub(crate) fn take_capture_action(&mut self) -> Option<CaptureAction> {
        if self.capture_attempted {
            return None;
        }
        let action = match self.desired_ownership {
            PointerOwnership::Captured if !self.applied_capture.is_active() => {
                Some(CaptureAction::Acquire)
            }
            PointerOwnership::Free if self.applied_capture != AppliedPointerCapture::None => {
                Some(CaptureAction::Release)
            }
            _ => None,
        }?;
        self.capture_attempted = true;
        Some(action)
    }

    pub(crate) fn capture_acquired(&mut self, mode: AppliedPointerCapture) {
        debug_assert!(mode.is_active());
        if !self.applied_capture.is_active() {
            self.acquisition_count += 1;
        }
        self.applied_capture = mode;
        if !self.virtual_cursor_initialized {
            self.virtual_cursor = (self.window_size.0 / 2.0, self.window_size.1 / 2.0);
            self.virtual_cursor_initialized = true;
        } else {
            self.virtual_cursor = self.clamp_virtual_cursor(self.virtual_cursor);
        }
        self.relative_motion_seen = false;
        self.refresh_cursor_visibility();
    }

    pub(crate) fn capture_failed(&mut self) {
        self.applied_capture = AppliedPointerCapture::None;
        self.refresh_cursor_visibility();
    }

    pub(crate) fn capture_released(&mut self) {
        if self.applied_capture != AppliedPointerCapture::None {
            self.release_count += 1;
        }
        self.applied_capture = AppliedPointerCapture::None;
        self.refresh_cursor_visibility();
    }

    pub(crate) fn capture_release_failed(&mut self) {
        self.applied_capture = AppliedPointerCapture::Unknown;
        self.refresh_cursor_visibility();
    }

    pub(crate) fn note_relative_motion(&mut self) -> bool {
        if self.relative_motion_seen {
            false
        } else {
            self.relative_motion_seen = true;
            true
        }
    }

    pub(crate) fn move_virtual_cursor(&mut self, delta: (f64, f64)) -> (f64, f64) {
        self.virtual_cursor = self.clamp_virtual_cursor((
            self.virtual_cursor.0 + delta.0,
            self.virtual_cursor.1 + delta.1,
        ));
        self.virtual_cursor
    }

    fn clamp_virtual_cursor(&self, position: (f64, f64)) -> (f64, f64) {
        (
            position.0.clamp(0.0, (self.window_size.0 - 1.0).max(0.0)),
            position.1.clamp(0.0, (self.window_size.1 - 1.0).max(0.0)),
        )
    }

    pub(crate) fn mouse_position(&self) -> (f64, f64) {
        match self.routing {
            InputRoutingMode::CameraLook if self.applied_capture.is_active() => {
                (self.window_size.0 / 2.0, self.window_size.1 / 2.0)
            }
            InputRoutingMode::CameraLook => self.absolute_cursor,
            InputRoutingMode::VirtualUiPointer => self.virtual_cursor,
            InputRoutingMode::FreePointer => self.absolute_cursor,
        }
    }

    pub(crate) fn motion_source(
        &self,
        backend: PointerBackend,
        preference: MouseAcceleration,
        relative_pointer_available: Option<bool>,
    ) -> MotionSource {
        if self.desired_ownership == PointerOwnership::Captured && !self.applied_capture.is_active()
        {
            return MotionSource::CursorMovedAccelerated;
        }
        match self.routing {
            InputRoutingMode::FreePointer => MotionSource::AbsolutePointer,
            InputRoutingMode::CameraLook => {
                if backend == PointerBackend::Wayland && relative_pointer_available == Some(false) {
                    MotionSource::CursorMovedAccelerated
                } else {
                    match preference {
                        MouseAcceleration::Unaccelerated => MotionSource::RelativeUnaccelerated,
                        MouseAcceleration::SystemAccelerated => {
                            MotionSource::RelativeUnacceleratedFallback
                        }
                    }
                }
            }
            InputRoutingMode::VirtualUiPointer => match (backend, preference) {
                (PointerBackend::X11, MouseAcceleration::SystemAccelerated) => {
                    MotionSource::CursorMovedAccelerated
                }
                (PointerBackend::Wayland, _) if relative_pointer_available == Some(false) => {
                    MotionSource::CursorMovedAccelerated
                }
                (PointerBackend::Wayland, MouseAcceleration::SystemAccelerated) => {
                    MotionSource::RelativeUnacceleratedFallback
                }
                (_, MouseAcceleration::Unaccelerated) => MotionSource::RelativeUnaccelerated,
                (PointerBackend::Other, MouseAcceleration::SystemAccelerated) => {
                    MotionSource::RelativeUnacceleratedFallback
                }
            },
        }
    }

    pub(crate) fn desired_ownership(&self) -> PointerOwnership {
        self.desired_ownership
    }

    pub(crate) fn applied_capture(&self) -> AppliedPointerCapture {
        self.applied_capture
    }

    pub(crate) fn routing(&self) -> InputRoutingMode {
        self.routing
    }

    pub(crate) fn cursor_visibility(&self) -> HostCursorVisibility {
        self.cursor_visibility
    }

    pub(crate) fn focused(&self) -> bool {
        self.focused
    }

    pub(crate) fn game_requests_capture(&self) -> bool {
        self.game_requests_capture
    }

    pub(crate) fn counts(&self) -> (u64, u64) {
        (self.acquisition_count, self.release_count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn captured() -> InputState {
        let mut state = InputState::new(1280, 720);
        state.set_focus(true);
        state.set_game_capture_request(true);
        assert_eq!(state.take_capture_action(), Some(CaptureAction::Acquire));
        state.capture_acquired(AppliedPointerCapture::Locked);
        state
    }

    #[test]
    fn camera_and_ui_routing_changes_keep_capture_unchanged() {
        let mut state = captured();
        assert_eq!(state.cursor_visibility(), HostCursorVisibility::Hidden);
        state.set_textbox_focus(true);
        assert_eq!(state.routing(), InputRoutingMode::VirtualUiPointer);
        assert_eq!(state.cursor_visibility(), HostCursorVisibility::Hidden);
        assert_eq!(state.take_capture_action(), None);
        state.set_textbox_focus(false);
        assert_eq!(state.routing(), InputRoutingMode::CameraLook);
        assert_eq!(state.cursor_visibility(), HostCursorVisibility::Hidden);
        assert_eq!(state.take_capture_action(), None);
        assert_eq!(state.counts(), (1, 0));
    }

    #[test]
    fn right_click_does_not_change_ownership_or_route() {
        let mut state = captured();
        for _ in 0..4 {
            assert_eq!(state.take_capture_action(), None);
        }
        assert_eq!(state.applied_capture(), AppliedPointerCapture::Locked);
        assert_eq!(state.counts(), (1, 0));
    }

    #[test]
    fn game_unlock_and_relock_each_apply_once() {
        let mut state = captured();
        state.set_game_capture_request(false);
        assert_eq!(state.routing(), InputRoutingMode::FreePointer);
        assert_eq!(state.cursor_visibility(), HostCursorVisibility::Visible);
        assert_eq!(state.take_capture_action(), Some(CaptureAction::Release));
        state.capture_released();
        assert_eq!(state.take_capture_action(), None);

        state.set_game_capture_request(true);
        assert_eq!(state.take_capture_action(), Some(CaptureAction::Acquire));
        state.capture_acquired(AppliedPointerCapture::Locked);
        assert_eq!(state.take_capture_action(), None);
        assert_eq!(state.counts(), (2, 1));
    }

    #[test]
    fn focus_loss_releases_and_focus_restore_reacquires_once() {
        let mut state = captured();
        state.set_focus(false);
        assert_eq!(state.desired_ownership(), PointerOwnership::Free);
        assert_eq!(state.take_capture_action(), Some(CaptureAction::Release));
        state.capture_released();
        assert_eq!(state.take_capture_action(), None);

        state.set_focus(true);
        assert_eq!(state.desired_ownership(), PointerOwnership::Captured);
        assert_eq!(state.take_capture_action(), Some(CaptureAction::Acquire));
        state.capture_acquired(AppliedPointerCapture::Locked);
        assert_eq!(state.take_capture_action(), None);
        assert_eq!(state.counts(), (2, 1));
    }

    #[test]
    fn failed_capture_is_not_retried_until_the_request_changes() {
        let mut state = InputState::new(1280, 720);
        state.set_focus(true);
        state.set_game_capture_request(true);
        assert_eq!(state.take_capture_action(), Some(CaptureAction::Acquire));
        state.capture_failed();
        for _ in 0..100 {
            assert_eq!(state.take_capture_action(), None);
        }
        state.set_game_capture_request(false);
        state.set_game_capture_request(true);
        assert_eq!(state.take_capture_action(), Some(CaptureAction::Acquire));
    }

    #[test]
    fn failed_release_waits_for_a_focus_transition_before_retrying() {
        let mut state = captured();
        state.set_game_capture_request(false);
        assert_eq!(state.take_capture_action(), Some(CaptureAction::Release));
        state.capture_release_failed();
        for _ in 0..100 {
            assert_eq!(state.take_capture_action(), None);
        }

        state.set_focus(false);
        assert_eq!(state.take_capture_action(), Some(CaptureAction::Release));
        state.capture_released();
        assert_eq!(state.take_capture_action(), None);
        assert_eq!(state.counts(), (1, 1));
    }

    #[test]
    fn virtual_cursor_keeps_fractional_motion_and_clamps_to_window() {
        let mut state = InputState::new(100, 80);
        state.set_focus(true);
        state.set_game_capture_request(true);
        state.take_capture_action();
        state.capture_acquired(AppliedPointerCapture::Locked);
        state.set_textbox_focus(true);

        for _ in 0..1000 {
            state.move_virtual_cursor((0.01, -0.01));
        }
        assert!((state.mouse_position().0 - 60.0).abs() < 1e-9);
        assert!((state.mouse_position().1 - 30.0).abs() < 1e-9);
        assert_eq!(state.move_virtual_cursor((1000.0, -1000.0)), (99.0, 0.0));
    }

    #[test]
    fn motion_source_reports_platform_fallbacks() {
        let mut state = captured();
        assert_eq!(
            state.motion_source(
                PointerBackend::Wayland,
                MouseAcceleration::SystemAccelerated,
                Some(true)
            ),
            MotionSource::RelativeUnacceleratedFallback
        );
        state.set_textbox_focus(true);
        assert_eq!(
            state.motion_source(
                PointerBackend::X11,
                MouseAcceleration::SystemAccelerated,
                None
            ),
            MotionSource::CursorMovedAccelerated
        );
        assert_eq!(
            state.motion_source(
                PointerBackend::Wayland,
                MouseAcceleration::Unaccelerated,
                Some(false)
            ),
            MotionSource::CursorMovedAccelerated
        );
    }
}
