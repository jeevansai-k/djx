//! Phrase-aware cue points on analysed audio: a synthetic dance track (2 pickup bars, 16-bar full
//! sections, 8-bar breakdowns, a 16-bar outro) goes through the real analyser, and the detected
//! phrase grid and Auto's cue points must land on the section lines in the audio.

use std::f64::consts::PI;
use std::sync::Arc;

use djx_core::analyzer::{analyze, ANALYSIS_RATE};
use djx_core::mix::{in_start, out_cue, EnergyProfile, TrackTiming};

const BPM: f64 = 128.0;
const START: f64 = 0.2;

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Pickup,
    Full,
    Breakdown,
    Outro,
}

/// Bars of each section, in order.
fn layout() -> Vec<(Section, usize)> {
    use Section::*;
    vec![(Pickup, 2), (Full, 16), (Breakdown, 8), (Full, 16), (Breakdown, 8), (Full, 16), (Outro, 16)]
}

fn render() -> (Vec<f32>, u32) {
    let sr = ANALYSIS_RATE;
    let period = 60.0 / BPM;
    let bars: Vec<Section> = layout().into_iter().flat_map(|(s, n)| std::iter::repeat_n(s, n)).collect();
    let secs = START + bars.len() as f64 * 4.0 * period + 0.5;
    let n = (secs * sr as f64) as usize;
    let mut x = vec![0f32; n];
    let mut noise = 0x9e37_79b9_7f4a_7c15u64;
    for i in 0..n {
        let t = i as f64 / sr as f64;
        let rel = t - START;
        if rel < 0.0 {
            continue;
        }
        let bar = (rel / (4.0 * period)) as usize;
        let Some(&sec) = bars.get(bar) else { continue };
        let in_beat = rel % period;
        let in_eighth = rel % (period / 2.0);
        let mut v = 0.0;
        let kick = matches!(sec, Section::Full | Section::Outro);
        if kick {
            let f = 50.0 + 90.0 * (-in_beat * 30.0).exp();
            v += 0.8 * (-in_beat * 9.0).exp() * (2.0 * PI * f * in_beat).sin();
        }
        if sec == Section::Full {
            // Off-beat bass.
            let off = (rel + period / 2.0) % period;
            v += 0.45 * (-off * 5.0).exp() * (2.0 * PI * 55.0 * rel).sin();
        }
        if matches!(sec, Section::Full | Section::Breakdown) {
            // Pad chord.
            v += 0.08 * [220.0, 277.2, 329.6].iter().map(|f| (2.0 * PI * f * rel).sin()).sum::<f64>();
        }
        // Hats on every eighth note, all through.
        noise ^= noise << 13;
        noise ^= noise >> 7;
        noise ^= noise << 17;
        let white = (noise >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0;
        v += 0.12 * (-in_eighth * 60.0).exp() * white;
        x[i] = v as f32;
    }
    (x, sr)
}

/// Start time (seconds) of section bar `k` in the audio.
fn bar_time(k: usize) -> f64 {
    START + k as f64 * 4.0 * 60.0 / BPM
}

#[test]
fn cue_points_land_on_the_sections_of_analysed_audio() {
    let (x, sr) = render();
    let a = analyze(&x, sr);
    assert!((a.grid.bpm - BPM).abs() < 0.5, "bpm {}", a.grid.bpm);
    let t = TrackTiming {
        duration: a.duration_secs,
        bpm: a.grid.bpm,
        period: a.grid.period,
        first_beat: a.grid.first_beat,
        downbeat_phase: a.grid.downbeat_phase,
        camelot: a.key.camelot.clone(),
        loudness_db: a.loudness_db,
        content_start: 0.0,
        content_end: a.duration_secs,
        profile: None,
        phrases: None,
        vocals: None,
        play_start: 0.0,
        play_end: a.duration_secs,
    }
    .with_profile(Arc::new(EnergyProfile::from_peaks(a.peaks.rate, &a.peaks.low, &a.peaks.mid, &a.peaks.high)));
    let g = t.phrase_grid().expect("a confident phrase grid");
    assert_eq!(g.length, 8);

    // Section lines in the audio: after the pickup, every 8 bars.
    let tol = 0.5 * t.period;
    let near_line = |secs: f64| (0..10).any(|j| (secs - bar_time(2 + 8 * j)).abs() < tol);
    let first_line = t.beat_time(t.downbeat_phase as i64 + 4 * g.offset as i64);
    assert!(near_line(first_line), "phrase grid starts at {first_line:.2}s");

    // Incoming: enters where the first full section starts (the pickup is skipped).
    let entry = t.beat_time(in_start(&t).beat);
    assert!((entry - bar_time(2)).abs() < tol, "entry {entry:.2}s, section at {:.2}s", bar_time(2));

    // Outgoing: mixes out where the outro starts.
    let outro_bar = layout().iter().take_while(|(s, _)| *s != Section::Outro).map(|(_, n)| n).sum::<usize>();
    let cue = out_cue(&t, 4, 0.0);
    let at = t.beat_time(cue.beat);
    assert!(cue.outro && cue.phrase, "{cue:?}");
    assert!((at - bar_time(outro_bar)).abs() < tol, "cue {at:.2}s, outro at {:.2}s", bar_time(outro_bar));
}
