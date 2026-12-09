// SPDX-License-Identifier: GPL-3.0-only
// Port of Tests/PixelCoreTests/PerformanceVerdictTests.swift.
use pixel_core::*;

fn m(q: &str, p95: f64, missed: f64) -> QualityMeasurement {
    QualityMeasurement {
        quality: q.into(),
        pair_ms_p50: p95 * 0.8,
        pair_ms_p95: p95,
        pairs: 100,
        generation_ms_p95: p95 * 0.6,
        present_ms_p95: p95 / 2.0,
        missed_fraction: missed,
    }
}

fn sustained(q: &str, early: f64, late: f64, missed: f64) -> SustainedMeasurement {
    let mut w = vec![early; 5];
    w.extend(vec![(early + late) / 2.0; 10]);
    w.extend(vec![late; 5]);
    SustainedMeasurement { quality: q.into(), window_cost_ms: w, pairs: 600, seconds: 20.0, missed_fraction: missed }
}

fn target() -> PerformanceTarget {
    PerformanceTarget::default() // 30 -> 60 fps, 4K output, busiest stage <= 75 %: limit 25 ms
}

#[test]
fn fast_gpu() {
    let s = sustained("Quality", 7.8, 7.7, 0.0);
    let v = PerformanceVerdict::evaluate(
        &target(),
        &[m("Quality", 9.0, 0.0), m("Balanced", 7.5, 0.0), m("Performance", 3.5, 0.0)],
        Some(&s),
        false,
    );
    assert!(v.possible);
    assert_eq!(v.recommended_quality.as_deref(), Some("Quality"));
    assert!((v.budget_share - 9.0 / (1000.0 / 30.0)).abs() < 1e-9);
}

#[test]
fn falls_back() {
    let s = sustained("Balanced", 18.0, 18.0, 0.0);
    let v = PerformanceVerdict::evaluate(
        &target(),
        &[m("Quality", 30.0, 0.0), m("Balanced", 20.0, 0.0), m("Performance", 8.0, 0.0)],
        Some(&s),
        false,
    );
    assert!(v.possible);
    assert_eq!(v.recommended_quality.as_deref(), Some("Balanced"));
}

#[test]
fn throttling() {
    let s = sustained("Balanced", 10.0, 14.0, 0.0);
    let v = PerformanceVerdict::evaluate(
        &target(),
        &[m("Quality", 30.0, 0.0), m("Balanced", 20.0, 0.0), m("Performance", 8.0, 0.0)],
        Some(&s),
        false,
    );
    assert!((v.slowdown - 1.4).abs() < 1e-9);
    assert!(v.possible);
    assert_eq!(v.recommended_quality.as_deref(), Some("Performance"));
}

#[test]
fn slow_gpu() {
    let s = sustained("Performance", 28.0, 29.0, 0.2);
    let v = PerformanceVerdict::evaluate(
        &target(),
        &[m("Quality", 60.0, 0.0), m("Balanced", 45.0, 0.0), m("Performance", 30.0, 0.0)],
        Some(&s),
        false,
    );
    assert!(!v.possible);
    assert!(v.recommended_quality.is_none());
    assert!(!v.reasons.is_empty());
}

#[test]
fn critical_thermal() {
    let s = sustained("Quality", 8.0, 8.0, 0.0);
    let v = PerformanceVerdict::evaluate(&target(), &[m("Quality", 9.0, 0.0)], Some(&s), true);
    assert!(!v.possible);
}

#[test]
fn missed_long_run() {
    let s = sustained("Quality", 8.0, 8.0, 0.03);
    let v = PerformanceVerdict::evaluate(&target(), &[m("Quality", 9.0, 0.0)], Some(&s), false);
    assert!(!v.possible);
}

#[test]
fn missed_in_sweep() {
    let s = sustained("Balanced", 14.0, 14.0, 0.0);
    let v = PerformanceVerdict::evaluate(&target(), &[m("Quality", 12.0, 0.05), m("Balanced", 14.0, 0.0)], Some(&s), false);
    assert_eq!(v.recommended_quality.as_deref(), Some("Balanced"));
}

#[test]
fn sixty_five_percent() {
    let s = sustained("Quality", 21.0, 21.5, 0.0);
    let v = PerformanceVerdict::evaluate(&target(), &[m("Quality", 21.7, 0.0)], Some(&s), false);
    assert!(v.possible);
}

#[test]
fn empty_sweep() {
    assert!(!PerformanceVerdict::evaluate(&target(), &[], None, false).possible);
}
