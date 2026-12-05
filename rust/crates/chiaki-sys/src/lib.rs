// SPDX-License-Identifier: GPL-3.0-only
//! Raw FFI to `c/include/pixel_remoteplay.h`, Pixel's narrow C API over
//! chiaki-ng (AGPL-3.0-only with OpenSSL exception). No chiaki type crosses
//! this boundary.
#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_int, c_uint, c_void};

#[repr(C)]
pub struct VRPSession {
    _private: [u8; 0],
}

/// Pairing result. Treat as a secret: store in the Keychain only.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VRPCredentials {
    pub regist_key: [c_char; 16],
    pub morning: [u8; 16],
    pub server_mac: [u8; 6],
    pub nickname: [c_char; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct VRPStats {
    pub packets_received: u64,
    pub packets_lost: u64,
    pub measured_bitrate_mbps: f64,
    pub video_samples: u64,
    pub frames_lost: u64,
}

pub const VRP_EVENT_CONNECTED: c_int = 0;
pub const VRP_EVENT_QUIT: c_int = 1;
pub const VRP_EVENT_LOGIN_PIN_REQUEST: c_int = 2;
pub const VRP_EVENT_FEC_FAILURE: c_int = 3;
pub const VRP_EVENT_LOG: c_int = 4;

pub const VRP_CODEC_H264: c_int = 0;
pub const VRP_CODEC_H265: c_int = 1;

pub const VRP_FEEDBACK_RUMBLE: c_int = 0;
pub const VRP_FEEDBACK_TRIGGERS: c_int = 1;
pub const VRP_FEEDBACK_HAPTICS: c_int = 2;
pub const VRP_FEEDBACK_HAPTIC_INTENSITY: c_int = 3;
pub const VRP_FEEDBACK_TRIGGER_INTENSITY: c_int = 4;

pub type vrp_video_cb =
    Option<unsafe extern "C" fn(buf: *const u8, size: usize, frames_lost: i32, recovered: bool, frame_index: u16, user: *mut c_void) -> bool>;
pub type vrp_event_cb = Option<unsafe extern "C" fn(kind: c_int, code: c_int, message: *const c_char, user: *mut c_void)>;
pub type vrp_audio_header_cb = Option<unsafe extern "C" fn(channels: c_uint, rate: c_uint, frame_size: c_uint, user: *mut c_void)>;
pub type vrp_audio_frame_cb = Option<unsafe extern "C" fn(buf: *const u8, size: usize, user: *mut c_void)>;
pub type vrp_feedback_cb = Option<unsafe extern "C" fn(kind: c_int, data: *const u8, size: usize, user: *mut c_void)>;

/// DualSense-layout controller state. `buttons` uses the VRP_BTN_* bits.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct VRPController {
    pub buttons: u32,
    pub l2: u8,
    pub r2: u8,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
}

pub const VRP_BTN_CROSS: u32 = 1 << 0;
pub const VRP_BTN_CIRCLE: u32 = 1 << 1;
pub const VRP_BTN_SQUARE: u32 = 1 << 2;
pub const VRP_BTN_TRIANGLE: u32 = 1 << 3;
pub const VRP_BTN_DPAD_LEFT: u32 = 1 << 4;
pub const VRP_BTN_DPAD_RIGHT: u32 = 1 << 5;
pub const VRP_BTN_DPAD_UP: u32 = 1 << 6;
pub const VRP_BTN_DPAD_DOWN: u32 = 1 << 7;
pub const VRP_BTN_L1: u32 = 1 << 8;
pub const VRP_BTN_R1: u32 = 1 << 9;
pub const VRP_BTN_L3: u32 = 1 << 10;
pub const VRP_BTN_R3: u32 = 1 << 11;
pub const VRP_BTN_OPTIONS: u32 = 1 << 12;
pub const VRP_BTN_CREATE: u32 = 1 << 13;
pub const VRP_BTN_TOUCHPAD: u32 = 1 << 14;
pub const VRP_BTN_PS: u32 = 1 << 15;

unsafe extern "C" {
    pub fn vrp_available() -> bool;
    pub fn vrp_backend_version() -> *const c_char;
    pub fn vrp_register(
        host: *const c_char,
        account_id: *const u8,
        pin: u32,
        broadcast: bool,
        out: *mut VRPCredentials,
        err: *mut c_char,
        err_len: usize,
        cancel: *mut c_int,
    ) -> c_int;
    pub fn vrp_session_start(
        host: *const c_char,
        creds: *const VRPCredentials,
        width: c_uint,
        height: c_uint,
        fps: c_uint,
        bitrate_kbps: c_uint,
        codec: c_int,
        video: vrp_video_cb,
        event: vrp_event_cb,
        audio_header: vrp_audio_header_cb,
        audio_frame: vrp_audio_frame_cb,
        dualsense: bool,
        controls_only: bool,
        feedback: vrp_feedback_cb,
        user: *mut c_void,
        err: *mut c_char,
        err_len: usize,
    ) -> *mut VRPSession;
    pub fn vrp_session_request_idr(s: *mut VRPSession) -> c_int;
    pub fn vrp_session_set_login_pin(s: *mut VRPSession, pin: *const c_char) -> c_int;
    pub fn vrp_session_stats(s: *mut VRPSession, out: *mut VRPStats);
    pub fn vrp_session_set_controller(s: *mut VRPSession, state: *const VRPController) -> c_int;
    pub fn vrp_wakeup(host: *const c_char, creds: *const VRPCredentials) -> c_int;
    pub fn vrp_session_stop(s: *mut VRPSession);
}

/// True when this build links chiaki-ng (Remote Play sessions work).
pub fn available() -> bool {
    unsafe { vrp_available() }
}

pub fn backend_version() -> String {
    unsafe { std::ffi::CStr::from_ptr(vrp_backend_version()) }.to_string_lossy().into_owned()
}
