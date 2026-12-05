// SPDX-License-Identifier: GPL-3.0-only
//! Small statistics helpers.

/// Fixed-capacity sample window with mean/percentile. Not thread safe.
#[derive(Clone, Debug)]
pub struct RollingStats {
    samples: Vec<f64>,
    head: usize,
    count: usize,
}

impl RollingStats {
    pub fn new(capacity: usize) -> Self {
        Self { samples: vec![0.0; capacity.max(1)], head: 0, count: 0 }
    }

    pub fn add(&mut self, v: f64) {
        if !v.is_finite() {
            return;
        }
        self.samples[self.head] = v;
        self.head = (self.head + 1) % self.samples.len();
        self.count = (self.count + 1).min(self.samples.len());
    }

    pub fn reset(&mut self) {
        self.head = 0;
        self.count = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn sample_count(&self) -> usize {
        self.count
    }

    pub fn mean(&self) -> f64 {
        if self.count == 0 {
            return 0.0;
        }
        self.values().iter().sum::<f64>() / self.count as f64
    }

    pub fn max(&self) -> f64 {
        self.values().into_iter().fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v)))).unwrap_or(0.0)
    }

    pub fn percentile(&self, p: f64) -> f64 {
        if self.count == 0 {
            return 0.0;
        }
        let mut s = self.values();
        s.sort_by(f64::total_cmp);
        let i = ((s.len() - 1) as f64 * p.clamp(0.0, 1.0)).round() as usize;
        s[i]
    }

    /// Samples oldest first.
    pub fn values(&self) -> Vec<f64> {
        if self.count < self.samples.len() {
            return self.samples[..self.count].to_vec();
        }
        let mut v = self.samples[self.head..].to_vec();
        v.extend_from_slice(&self.samples[..self.head]);
        v
    }
}

impl Default for RollingStats {
    fn default() -> Self {
        Self::new(120)
    }
}

/// Counts events per second over a sliding window of timestamps.
#[derive(Clone, Debug)]
pub struct RateMeter {
    times: Vec<f64>,
    pub window: f64,
}

impl RateMeter {
    pub fn new(window: f64) -> Self {
        Self { times: Vec::new(), window }
    }

    pub fn tick(&mut self, t: f64) {
        self.times.push(t);
        let cutoff = t - self.window;
        if let Some(first) = self.times.iter().position(|&x| x >= cutoff) {
            if first > 0 {
                self.times.drain(..first);
            }
        }
    }

    pub fn rate(&self, now: f64) -> f64 {
        let recent: Vec<f64> = self.times.iter().copied().filter(|&x| x >= now - self.window).collect();
        match (recent.first(), recent.last()) {
            (Some(&a), Some(&b)) if recent.len() >= 2 && b > a => (recent.len() - 1) as f64 / (b - a),
            _ => 0.0,
        }
    }
}

impl Default for RateMeter {
    fn default() -> Self {
        Self::new(1.0)
    }
}
