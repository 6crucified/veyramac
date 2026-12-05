// SPDX-License-Identifier: GPL-3.0-only
// Port of Tests/PixelCoreTests/CoreTests.swift.
use pixel_core::*;
use std::collections::HashSet;

const NEW: PictureDifference = PictureDifference { mean_abs_diff: 0.05, changed_fraction: 0.4 };
const SAME: PictureDifference = PictureDifference { mean_abs_diff: 0.0001, changed_fraction: 0.0 };

// ---- Content cadence and repeat removal ----

#[test]
fn thirty_in_sixty() {
    let mut c = ContentCadence::new();
    let mut kept = 0;
    for i in 0..120 {
        let t = i as f64 / 60.0;
        let d = c.observe(t, if i == 0 { None } else if i % 2 == 0 { Some(NEW) } else { Some(SAME) });
        if d.keep {
            kept += 1;
        }
    }
    assert_eq!(kept, 60);
    assert_eq!(c.content_rate(), 30.0);
    assert_eq!(c.transport_rate(), 60.0);
    assert_eq!(c.stats().repeats, 60);
}

#[test]
fn real_sixty_never_dropped() {
    let mut c = ContentCadence::new();
    for i in 0..120 {
        c.observe(i as f64 / 60.0, if i == 0 { None } else { Some(NEW) });
    }
    assert_eq!(c.stats().kept, 120);
    assert_eq!(c.content_rate(), 60.0);
}

#[test]
fn jitter_gets_cadence_corrected() {
    let mut c = ContentCadence::new();
    let mut rng = SplitMix::new(3);
    let mut times = Vec::new();
    for i in 0..90 {
        let t = i as f64 / 30.0 + (rng.next_unit() - 0.5) * 0.004;
        times.push(c.observe(t, if i == 0 { None } else { Some(NEW) }).content_time);
    }
    let intervals: Vec<f64> = times.windows(2).map(|w| w[1] - w[0]).collect();
    let worst = intervals[intervals.len() - 60..].iter().map(|d| (d - 1.0 / 30.0).abs()).fold(0.0, f64::max);
    assert!(worst < 0.0045, "content intervals deviate by {worst}");
    assert!((c.content_rate() - 30.0).abs() < 0.1);
}

#[test]
fn dedup_disabled_keeps_everything() {
    let mut c = ContentCadence::new();
    c.dedup_enabled = false;
    for i in 0..10 {
        assert!(c.observe(i as f64 / 60.0, Some(SAME)).keep);
    }
}

#[test]
fn static_hold() {
    let mut c = ContentCadence::new();
    for i in 0..20 {
        c.observe(i as f64 / 30.0, if i == 0 { None } else { Some(NEW) });
    }
    let mut holds = 0;
    for i in 20..80 {
        let d = c.observe(i as f64 / 60.0 + 0.34, Some(SAME));
        if d.keep {
            assert_eq!(d.reason, CadenceReason::StaticHold);
            holds += 1;
        }
    }
    assert!(holds > 0 && holds < 20);
}

#[test]
fn rate_snapping() {
    assert_eq!(snap_frame_rate(29.6), 29.97);
    assert_eq!(snap_frame_rate(30.4), 30.0);
    assert_eq!(snap_frame_rate(59.2), 59.94);
    assert_eq!(snap_frame_rate(37.0), 37.0);
}

#[test]
fn interpolation_policy() {
    use FrameGenerationMode::*;
    assert!(should_interpolate(30.0, 60.0, Auto));
    assert!(should_interpolate(30.0, 120.0, Auto));
    assert!(should_interpolate(40.0, 60.0, Auto));
    assert!(!should_interpolate(60.0, 60.0, Auto));
    assert!(!should_interpolate(50.0, 60.0, Auto));
    assert!(should_interpolate(50.0, 60.0, On));
    assert!(!should_interpolate(30.0, 60.0, Off));
}

// ---- Presentation planner ----

struct Run {
    source: f64,
    display: f64,
    seconds: f64,
    interpolate: bool,
    target: f64,
    motion_delay: f64,
    transport: f64,
    lead: Option<f64>,
    offset: f64,
}

impl Run {
    fn new(source: f64, display: f64) -> Self {
        Self {
            source,
            display,
            seconds: 3.0,
            interpolate: true,
            target: 0.0,
            motion_delay: 0.008,
            transport: 0.004,
            lead: None,
            offset: 0.0,
        }
    }

    /// Simulates a source and a display, returns the decisions in steady state.
    fn go(&self, p: &mut PresentationPlanner) -> Vec<PresentationDecision> {
        p.config.interpolate = self.interpolate;
        p.config.target_output_rate = self.target;
        let mut frames: Vec<PlannerFrame> = Vec::new();
        let mut arrivals: std::collections::VecDeque<(f64, PlannerFrame)> = (0..(self.seconds * self.source) as usize + 2)
            .map(|i| {
                let t = 1.0 + self.offset + i as f64 / self.source;
                (t + self.transport, PlannerFrame::new(i as u64 + 1, t, false))
            })
            .collect();
        let mut out = Vec::new();
        let di = 1.0 / self.display;
        let ahead = self.lead.unwrap_or(di);
        let mut tick = 1.0;
        while tick < 1.0 + self.seconds {
            while let Some(a) = arrivals.front().copied() {
                if a.0 > tick - ahead {
                    break;
                }
                arrivals.pop_front();
                p.record_transport(self.transport);
                p.record_processing(self.motion_delay);
                frames.push(a.1);
            }
            for i in 0..frames.len().saturating_sub(1) {
                if !frames[i].motion_ready && frames[i + 1].time + self.transport + self.motion_delay <= tick - ahead {
                    frames[i].motion_ready = true;
                }
            }
            if frames.len() > 6 {
                let n = frames.len() - 6;
                frames.drain(..n);
            }
            let d = p.plan(tick, di, &frames, Some(tick - ahead));
            if tick > 1.5 {
                out.push(d);
            }
            tick += di;
        }
        out
    }
}

fn phases(d: &[PresentationDecision]) -> Vec<f64> {
    d.iter().filter_map(|x| if let PresentationDecision::Generated { phase, .. } = x { Some(*phase) } else { None }).collect()
}

fn real_ids(d: &[PresentationDecision]) -> Vec<u64> {
    d.iter().filter_map(|x| if let PresentationDecision::Real { id } = x { Some(*id) } else { None }).collect()
}

fn unique(ids: &[u64]) -> bool {
    ids.iter().collect::<HashSet<_>>().len() == ids.len()
}

#[test]
fn thirty_to_sixty() {
    let d = Run::new(30.0, 60.0).go(&mut PresentationPlanner::new());
    let gens = phases(&d);
    let real = real_ids(&d);
    assert!((gens.len() as i64 - real.len() as i64).abs() <= 2, "gens {} real {}", gens.len(), real.len());
    assert!(gens.iter().all(|p| (p - 0.5).abs() < 0.05));
    assert!(unique(&real), "real picture shown twice");
}

#[test]
fn waits_only_for_midpoint() {
    let mut p = PresentationPlanner::new();
    Run::new(30.0, 60.0).go(&mut p);
    let floor = 1.0 / 30.0 - 1.0 / 60.0 + 1.0 / 60.0 + 0.004 + 0.008 + LatencyMode::Balanced.margin();
    let l = p.stats().latency;
    assert!(l >= floor - 0.001 && l < floor + 1.0 / 60.0, "latency {l}");
    assert!(p.stats().late <= 1);
}

#[test]
fn just_in_time() {
    let mut saved = 0.0;
    for k in 0..8 {
        let (mut slow, mut fast) = (PresentationPlanner::new(), PresentationPlanner::new());
        let off = k as f64 / 8.0 / 60.0;
        Run { offset: off, ..Run::new(30.0, 60.0) }.go(&mut slow);
        Run { offset: off, lead: Some(0.004), ..Run::new(30.0, 60.0) }.go(&mut fast);
        assert!(fast.stats().latency <= slow.stats().latency + 0.0005);
        assert!(fast.stats().late <= 1);
        saved += (slow.stats().latency - fast.stats().latency) / 8.0;
    }
    assert!(saved > 0.010, "mean saving {saved}");
    let mut fast = PresentationPlanner::new();
    let d = Run { offset: 0.003, lead: Some(0.004), ..Run::new(30.0, 60.0) }.go(&mut fast);
    let gens = phases(&d);
    let ids = real_ids(&d);
    assert!((gens.len() as i64 - ids.len() as i64).abs() <= 2, "gens {} real {}", gens.len(), ids.len());
    assert!(gens.iter().all(|p| (p - 0.5).abs() < 0.05));
    assert!(unique(&ids));
    assert!(fast.stats().late <= 1);
}

#[test]
fn thirty_to_120_phases() {
    let d = Run::new(30.0, 120.0).go(&mut PresentationPlanner::new());
    let set: HashSet<i64> = phases(&d).iter().map(|p| (p * 4.0).round() as i64).collect();
    assert_eq!(set, HashSet::from([1, 2, 3]));
}

#[test]
fn film_monotonic() {
    let d = Run::new(24.0, 60.0).go(&mut PresentationPlanner::new());
    let mut last = -1.0;
    for x in d {
        let t = match x {
            PresentationDecision::Real { id } => id as f64,
            PresentationDecision::Generated { a, phase, .. } => a as f64 + phase,
            _ => continue,
        };
        assert!(t >= last);
        last = t;
    }
}

#[test]
fn target_rate_on_120hz() {
    let d = Run { target: 60.0, ..Run::new(30.0, 120.0) }.go(&mut PresentationPlanner::new());
    let repeats = d.iter().filter(|x| **x == PresentationDecision::RepeatLast).count();
    assert!((repeats as f64 / d.len() as f64 - 0.5).abs() < 0.05);
}

#[test]
fn pass_through() {
    let mut p = PresentationPlanner::new();
    p.config.interpolate = false;
    let frames = [PlannerFrame::new(1, 1.0, false), PlannerFrame::new(2, 1.0167, false)];
    assert_eq!(p.plan(1.03, 1.0 / 60.0, &frames, None), PresentationDecision::Real { id: 2 });
}

#[test]
fn large_gap_never_interpolated() {
    let mut p = PresentationPlanner::new();
    let frames = [PlannerFrame::new(1, 1.0, true), PlannerFrame::new(2, 1.5, false)];
    for k in 0..60 {
        let d = p.plan(1.5 + k as f64 / 60.0, 1.0 / 60.0, &frames, None);
        assert!(!matches!(d, PresentationDecision::Generated { .. }));
    }
}

#[test]
fn late_fallback_adapts() {
    let d = Run { motion_delay: 0.030, ..Run::new(30.0, 60.0) }.go(&mut PresentationPlanner::new());
    assert!(phases(&d).len() > d.len() / 3);
}

// ---- Stats helpers ----

#[test]
fn rolling() {
    let mut r = RollingStats::new(4);
    for v in [1.0, 2.0, 3.0, 4.0, 5.0, 6.0] {
        r.add(v);
    }
    assert_eq!(r.values(), vec![3.0, 4.0, 5.0, 6.0]);
    assert_eq!(r.mean(), 4.5);
    assert_eq!(r.percentile(0.0), 3.0);
    assert_eq!(r.percentile(1.0), 6.0);
}

#[test]
fn rate_meter() {
    let mut m = RateMeter::new(1.0);
    for i in 0..61 {
        m.tick(i as f64 / 60.0);
    }
    assert!((m.rate(1.0) - 60.0).abs() < 0.5);
}

// ---- HUD-aware repeat removal ----

#[test]
fn hud_at_60() {
    let mut c = ContentCadence::new();
    let world = PictureDifference::new(6.0 / 255.0, 0.55);
    let hud_only = PictureDifference::new(0.4 / 255.0 + 0.3 / 255.0, 0.03);
    for i in 0..180 {
        c.observe(i as f64 / 60.0, if i == 0 { None } else if i % 2 == 0 { Some(world) } else { Some(hud_only) });
    }
    assert_eq!(c.content_rate(), 30.0);
    assert!(c.stats().partial_repeats > 80);
}

#[test]
fn small_global_motion_not_hud() {
    let mut c = ContentCadence::new();
    let big = PictureDifference::new(5.0 / 255.0, 0.5);
    let slow = PictureDifference::new(0.9 / 255.0, 0.3);
    for i in 0..120 {
        c.observe(i as f64 / 60.0, if i == 0 { None } else if i < 60 { Some(big) } else { Some(slow) });
    }
    assert_eq!(c.stats().partial_repeats, 0);
    assert_eq!(c.content_rate(), 60.0);
}

// ---- Latency robustness ----

#[test]
fn slow_real_frames_kept_at_30() {
    let mut c = ContentCadence::new();
    let fast = PictureDifference::new(6.0 / 255.0, 0.5);
    let slow = PictureDifference::new(0.9 / 255.0, 0.04);
    for i in 0..120 {
        c.observe(i as f64 / 30.0, if i == 0 { None } else if i < 60 { Some(fast) } else { Some(slow) });
    }
    assert_eq!(c.stats().partial_repeats, 0);
    assert!(c.stats().kept >= 118);
}

/// Drives the planner through steady play, a long still scene, and resumed play.
fn latencies(mode: LatencyMode, jitter: f64) -> (f64, f64) {
    let mut p = PresentationPlanner::new();
    p.config.latency_mode = mode;
    let di = 1.0 / 60.0;
    let mut frames: Vec<PlannerFrame> = Vec::new();
    let mut id = 0u64;
    let mut t = 1.0;
    let mut rng = SplitMix::new(5);
    let (mut steady, mut after) = (0.0, 0.0);
    let mut tick = 1.0;
    while tick < 12.0 {
        let moving = tick < 4.0 || tick > 8.0;
        while t <= tick - 0.004 {
            id += 1;
            frames.push(PlannerFrame::new(id, t, false));
            p.record_transport(0.004 + rng.next_unit() * jitter);
            p.record_processing(0.010 + rng.next_unit() * jitter);
            let n = frames.len();
            if n >= 2 {
                frames[n - 2].motion_ready = true;
            }
            if frames.len() > 5 {
                frames.remove(0);
            }
            t += if moving { 1.0 / 30.0 } else { 0.133 };
        }
        p.plan(tick, di, &frames, None);
        if (tick - 3.9).abs() < di / 2.0 {
            steady = p.stats().latency;
        }
        if (tick - 11.9).abs() < di / 2.0 {
            after = p.stats().latency;
        }
        tick += di;
    }
    (steady, after)
}

#[test]
fn recovers_after_still() {
    let (steady, after) = latencies(LatencyMode::Balanced, 0.008);
    assert!(after < steady + 0.018, "steady {steady} after still {after}");
}

#[test]
fn modes_ordered() {
    let lo = latencies(LatencyMode::Lowest, 0.040).0;
    let hi = latencies(LatencyMode::Smoothest, 0.040).0;
    assert!(lo < hi - 0.008, "lowest {lo} smoothest {hi}");
}

// ---- Stream clock ----

#[test]
fn console_index_gap() {
    let mut c = StreamClock::new(1.0 / 30.0);
    let mut t = 10.0;
    c.next(t, Some(100), 0);
    t += 1.0 / 30.0;
    let a = c.next(t, Some(101), 0);
    t += 6.0 / 30.0;
    let b = c.next(t, Some(107), 0);
    assert_eq!(b.missing, 5);
    assert!(((b.host_time - a.host_time) - 6.0 / 30.0).abs() < 1e-9);
}

#[test]
fn frame_number_wraps() {
    let mut c = StreamClock::new(1.0 / 30.0);
    c.next(1.0, Some(65534), 0);
    c.next(1.0 + 1.0 / 30.0, Some(65535), 0);
    let s = c.next(1.0 + 3.0 / 30.0, Some(1), 0);
    assert_eq!(s.missing, 1);
    assert!(!s.restarted);
}

#[test]
fn stream_jitter_on_grid() {
    let mut c = StreamClock::new(1.0 / 30.0);
    let mut rng = SplitMix::new(9);
    let mut times = Vec::new();
    for i in 0..300 {
        let arrival = 5.0 + i as f64 / 30.0 + 0.003 + rng.next_unit() * 0.012;
        times.push(c.next(arrival, Some(i as u16), 0).host_time);
    }
    assert!(times[149..].windows(2).all(|w| ((w[1] - w[0]) - 1.0 / 30.0).abs() < 1e-4));
}

#[test]
fn index_jump_recovers() {
    let mut c = StreamClock::new(1.0 / 60.0);
    let mut idx: u16 = 0;
    let mut lag = 0.0;
    for i in 0..600 {
        let arrival = 3.0 + i as f64 / 60.0 + 0.002 * (i % 3) as f64;
        idx = idx.wrapping_add(if i % 60 == 30 { 7 } else { 1 });
        lag = arrival - c.next(arrival, Some(idx), 0).host_time;
    }
    assert!(lag < 0.12, "lag {lag}");
    let mut steady = StreamClock::new(1.0 / 60.0);
    for i in 0..400 {
        let arrival = 3.0 + i as f64 / 60.0 + 0.002 * (i % 3) as f64;
        lag = arrival - steady.next(arrival, Some(i as u16), 0).host_time;
    }
    assert!(lag < 0.005, "steady lag {lag}");
}

#[test]
fn losses_advance_grid_without_numbers() {
    let mut c = StreamClock::new(1.0 / 30.0);
    c.next(1.0, None, 0);
    let s = c.next(1.0 + 3.0 / 30.0, None, 2);
    assert_eq!(s.missing, 2);
    assert!((s.host_time - (1.0 + 3.0 / 30.0)).abs() < 1e-9);
}

// ---- Synthetic scene ----

#[test]
fn scene_is_deterministic_and_moves() {
    let s = SyntheticScene::new(320, 180, (24, -8), (-36, 14), 64, 7);
    let a = s.render(0.0);
    assert_eq!(a, SyntheticScene::new(320, 180, (24, -8), (-36, 14), 64, 7).render(0.0));
    let b = s.render(1.0);
    let (ab, bb) = (bgra_bytes(&a), bgra_bytes(&b));
    assert_eq!(psnr_bgra(&ab, &ab, 320, 180, 8), 99.0);
    assert!(psnr_bgra(&ab, &bb, 320, 180, 8) < 30.0);
    assert!(a.iter().all(|p| p >> 24 == 0xFF));
}
