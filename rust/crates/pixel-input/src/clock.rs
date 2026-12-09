// SPDX-License-Identifier: GPL-3.0-only
//! Mach host clock in seconds (same base as CACurrentMediaTime, CMClockGetHostTimeClock
//! and CADisplayLink timestamps).

use std::sync::OnceLock;

use objc2_core_media::{CMClock, CMTime};

fn timebase() -> (u32, u32) {
    static TB: OnceLock<(u32, u32)> = OnceLock::new();
    *TB.get_or_init(|| {
        let mut info = libc::mach_timebase_info { numer: 0, denom: 0 };
        unsafe { libc::mach_timebase_info(&mut info) };
        (info.numer, info.denom)
    })
}

/// Host time now, seconds.
pub fn host_now() -> f64 {
    host_seconds_from_ticks(unsafe { libc::mach_absolute_time() })
}

pub fn host_seconds_from_ticks(t: u64) -> f64 {
    let (n, d) = timebase();
    t as f64 * n as f64 / d as f64 / 1e9
}

pub fn host_ticks_from_seconds(s: f64) -> u64 {
    let (n, d) = timebase();
    (s * 1e9 * d as f64 / n as f64) as u64
}

pub fn cm_seconds(t: CMTime) -> f64 {
    if t.timescale == 0 { f64::NAN } else { t.value as f64 / t.timescale as f64 }
}

/// Maps `time` measured on `clock` onto the host clock.
pub fn host_seconds(time: CMTime, clock: Option<&CMClock>) -> f64 {
    let Some(clock) = clock else { return host_now() };
    if time.timescale == 0 {
        return host_now();
    }
    let host = unsafe { CMClock::host_time_clock() };
    let t = unsafe { objc2_core_media::CMSyncConvertTime(time, clock.as_ref(), host.as_ref()) };
    cm_seconds(t)
}
