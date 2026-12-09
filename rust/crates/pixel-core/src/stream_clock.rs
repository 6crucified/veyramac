// SPDX-License-Identifier: GPL-3.0-only
//! De-jitter clock for network streams (Remote Play).
//!
//! Pictures arrive with network and decode jitter. Each one is placed on the
//! stream's nominal grid (index × period) and shifted by the smallest recent
//! arrival offset (a sliding minimum), so the content time is the earliest
//! instant the picture could have arrived and the rest is measured jitter.
//!
//! The grid index comes from the console's own frame number when available.
//! Counting delivered pictures is not enough: chiaki drops P-frames silently
//! while it waits for a keyframe after packet loss, and the damaged-picture
//! hold hides more. Under-counting squeezes real time, so frame generation
//! would interpolate a 150 ms jump as if it were 33 ms and the planner would
//! see the picture as very late.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StreamSample {
    /// Content time on the nominal grid (host seconds).
    pub host_time: f64,
    /// Stream frames missing between the previous delivered picture and this one.
    pub missing: i64,
    /// True when the clock restarted (first picture, long stall).
    pub restarted: bool,
}

#[derive(Clone, Debug)]
pub struct StreamClock {
    pub period: f64,
    index: i64,
    last_console: Option<u16>,
    offsets: Vec<(i64, f64)>,
    offset: Option<f64>,
    /// Offsets are kept for this many stream frames (4 s at 30 fps).
    pub window: i64,
}

impl StreamClock {
    pub fn new(period: f64) -> Self {
        Self { period, index: -1, last_console: None, offsets: Vec::new(), offset: None, window: 120 }
    }

    pub fn reset(&mut self) {
        self.index = -1;
        self.last_console = None;
        self.offsets.clear();
        self.offset = None;
    }

    /// * `arrival`: host time the picture became available (decoded).
    /// * `console_index`: the console's 16-bit frame number, if known.
    /// * `lost`: frames the transport reported lost before this one (fallback).
    pub fn next(&mut self, arrival: f64, console_index: Option<u16>, lost: i64) -> StreamSample {
        let mut step = 1 + lost.max(0);
        if let (Some(c), Some(l)) = (console_index, self.last_console) {
            let d = c.wrapping_sub(l) as i64;
            if (1..2000).contains(&d) {
                step = d; // 0 or huge: reordered/reset stream, keep the fallback
            }
        }
        if console_index.is_some() {
            self.last_console = console_index;
        }
        if self.index < 0 {
            self.index = 0;
            self.offsets = vec![(0, arrival)];
            self.offset = Some(arrival);
            return StreamSample { host_time: arrival, missing: 0, restarted: true };
        }
        self.index += step;
        let nominal = self.index as f64 * self.period;
        self.offsets.push((self.index, arrival - nominal));
        let (index, window) = (self.index, self.window);
        self.offsets.retain(|o| index - o.0 <= window);
        // Follow a lower minimum at once (the path got faster); rise gradually
        // when an old minimum leaves the window, so content times never jump.
        // The rise is proportional to the gap: a console frame number that
        // runs ahead of real time drops the minimum by a whole frame or more,
        // and a fixed tiny rise took minutes to undo it.
        let floor = self.offsets.iter().map(|o| o.1).fold(f64::INFINITY, f64::min);
        let floor = if floor.is_finite() { floor } else { arrival - nominal };
        let previous = self.offset.unwrap_or(floor);
        let gap = floor - previous;
        let offset = if gap <= 0.0 { floor } else { previous + gap.min(0.00002_f64.max(gap * 0.03)) };
        self.offset = Some(offset);
        // Long stall (Wi-Fi hiccup, console menu) or a stream that sped up for
        // good: restart rather than report a huge transport delay.
        if arrival - (nominal + offset) > 0.5 {
            self.index = 0;
            self.offsets = vec![(0, arrival)];
            self.offset = Some(arrival);
            return StreamSample { host_time: arrival, missing: step - 1, restarted: true };
        }
        StreamSample { host_time: nominal + offset, missing: step - 1, restarted: false }
    }
}
