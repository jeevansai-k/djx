//! Transition geometry, presets, mix plans and the renderer shared by the real-time engine and the
//! offline exporter.
//!
//! Geometry is expressed in *master beats* `phi`. Before the overlap the master clock follows the
//! outgoing track; across the N-bar overlap the master tempo ramps linearly (in beats) from the
//! outgoing BPM to the incoming BPM, so both decks stay locked to one grid:
//!
//! ```text
//!   out_src(phi) = out_cue + phi * p_out        rate_out = p_out * bpm(phi) / 60
//!   in_src(phi)  = in_cue  + phi * p_in         rate_in  = p_in  * bpm(phi) / 60
//! ```
//!
//! `rate_out` is 1 at the start of the overlap, `rate_in` is 1 at the end.

use std::sync::Arc;

use crate::analyzer::VocalEnvelope;
use crate::api::{CurveNode, DeckCurves, TransitionPreset, TransitionSpec};
use crate::decoder::DecodedAudio;
use crate::dsp_graph::{eval_curve, normalize_curve, DeckChain, DeckParams, Limiter, Wsola, NEUTRAL_EQ, NEUTRAL_FX, NEUTRAL_VOLUME};
use crate::phrase::PhraseGrid;
use crate::smart_reorder::{camelot_score, tempo_distance};

pub const ALLOWED_BARS: [u32; 4] = [2, 4, 8, 16];
/// Maximum pitch-locked stretch either way.
pub const MAX_STRETCH: f64 = 0.15;
/// Loudness normalisation target (gated RMS, dBFS) and trim limits.
pub const TARGET_LOUDNESS_DB: f64 = -12.0;

pub fn snap_bars(bars: u32) -> u32 {
    *ALLOWED_BARS.iter().min_by_key(|&&b| (b as i64 - bars as i64).abs()).unwrap_or(&8)
}

/// Band energy over time, derived from the analysed 3-band waveform peaks. Drives the Auto
/// preset (where the bass enters/leaves, how dense each side is) and silence-aware cue points.
#[derive(Debug, Clone)]
pub struct EnergyProfile {
    /// Values per second.
    pub rate: f64,
    pub low: Vec<f32>,
    pub total: Vec<f32>,
    /// "Typical" levels of this track (upper-middle percentile), used to normalise.
    pub low_ref: f32,
    pub total_ref: f32,
}

fn percentile_f32(v: &[f32], q: f64) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    let idx = ((s.len() - 1) as f64 * q).round() as usize;
    let (_, x, _) = s.select_nth_unstable_by(idx, |a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    *x
}

impl EnergyProfile {
    pub fn from_peaks(rate: f64, low: &[u8], mid: &[u8], high: &[u8]) -> Self {
        let n = low.len().min(mid.len()).min(high.len());
        let low: Vec<f32> = low[..n].iter().map(|&v| v as f32).collect();
        let total: Vec<f32> = (0..n).map(|i| (low[i] + mid[i] as f32 + high[i] as f32) / 3.0).collect();
        let total_ref = percentile_f32(&total, 0.6).max(1.0);
        let low_ref = percentile_f32(&low, 0.6).max(0.15 * total_ref).max(1.0);
        Self { rate, low, total, low_ref, total_ref }
    }

    /// Mean (low, total) energy between two source times, normalised so ~1.0 is typical for the
    /// track. Outside the track the energy is 0.
    pub fn window(&self, a: f64, b: f64) -> (f64, f64) {
        let n = self.total.len() as i64;
        let i0 = ((a * self.rate).floor() as i64).clamp(0, n);
        let i1 = ((b * self.rate).ceil() as i64).clamp(0, n);
        if i1 <= i0 {
            return (0.0, 0.0);
        }
        let (mut l, mut t) = (0.0f64, 0.0f64);
        for i in i0 as usize..i1 as usize {
            l += self.low[i] as f64;
            t += self.total[i] as f64;
        }
        let len = (i1 - i0) as f64;
        ((l / len / self.low_ref as f64).min(3.0), (t / len / self.total_ref as f64).min(3.0))
    }

    /// First and last moments with real musical content (silence and fade tails excluded).
    pub fn content_bounds(&self, duration: f64) -> (f64, f64) {
        let threshold = 0.15 * self.total_ref;
        // Short gaps (a breath between notes) must not end the content.
        let hold = (self.rate * 0.25).max(1.0) as usize;
        let loud = |i: usize| {
            let a = i.saturating_sub(hold);
            let b = (i + hold + 1).min(self.total.len());
            self.total[a..b].iter().any(|&v| v > threshold)
        };
        let first = (0..self.total.len()).find(|&i| self.total[i] > threshold);
        let last = (0..self.total.len()).rev().find(|&i| loud(i) && self.total[i] > threshold);
        match (first, last) {
            (Some(f), Some(l)) if l > f => (f as f64 / self.rate, ((l + 1) as f64 / self.rate).min(duration)),
            _ => (0.0, duration),
        }
    }
}

/// Per-track timing facts needed for mixing.
#[derive(Debug, Clone)]
pub struct TrackTiming {
    pub duration: f64,
    pub bpm: f64,
    pub period: f64,
    pub first_beat: f64,
    pub downbeat_phase: usize,
    pub camelot: String,
    pub loudness_db: f64,
    /// Musical content span (leading/trailing silence excluded).
    pub content_start: f64,
    pub content_end: f64,
    pub profile: Option<Arc<EnergyProfile>>,
    /// Phrase grid found in the music (needs `profile`).
    pub phrases: Option<Arc<PhraseGrid>>,
    /// Where vocals / lead lines play (tracks analysed before this existed have none yet).
    pub vocals: Option<Arc<VocalEnvelope>>,
    /// Playlist trim: only `play_start..play_end` of the source is heard.
    pub play_start: f64,
    pub play_end: f64,
}

impl TrackTiming {
    pub fn beat_time(&self, i: i64) -> f64 {
        self.first_beat + i as f64 * self.period
    }

    pub fn beat_count(&self) -> i64 {
        if self.period <= 0.0 {
            return 0;
        }
        ((self.duration - self.first_beat) / self.period).floor() as i64 + 1
    }

    /// Restrict playback to `start..end` seconds (playlist trim).
    pub fn with_trim(mut self, start: f64, end: f64) -> Self {
        let start = start.clamp(0.0, self.duration);
        let end = end.clamp(start, self.duration);
        if end - start >= 1.0 {
            self.play_start = start;
            self.play_end = end;
        }
        self
    }

    /// Musical content inside the trim window.
    pub fn window(&self) -> (f64, f64) {
        (self.content_start.max(self.play_start), self.content_end.min(self.play_end).max(self.play_start))
    }

    /// Attach an energy profile and derive the content span and phrase grid from it.
    pub fn with_profile(mut self, profile: Arc<EnergyProfile>) -> Self {
        let (a, b) = profile.content_bounds(self.duration);
        self.content_start = a;
        self.content_end = b;
        if self.period > 0.0 {
            let db = self.downbeat_phase as i64;
            let (mut low, mut total) = (Vec::new(), Vec::new());
            let mut k = 0i64;
            while self.beat_time(db + 4 * k + 4) <= self.duration + 1e-9 {
                let (l, t) = profile.window(self.beat_time(db + 4 * k), self.beat_time(db + 4 * k + 4));
                low.push(l);
                total.push(t);
                k += 1;
            }
            self.phrases = Some(Arc::new(PhraseGrid::detect(low, total)));
        }
        self.profile = Some(profile);
        self
    }

    /// Mean vocal/lead presence (0..1) between two source times, if known.
    pub fn vocal_level(&self, a: f64, b: f64) -> Option<f64> {
        let v = self.vocals.as_ref()?;
        let n = v.values.len() as i64;
        let i0 = ((a * v.rate).floor() as i64).clamp(0, n);
        let i1 = ((b * v.rate).ceil() as i64).clamp(0, n);
        if i1 <= i0 {
            return Some(0.0);
        }
        let sum: f64 = v.values[i0 as usize..i1 as usize].iter().map(|&x| x as f64 / 255.0).sum();
        Some(sum / (i1 - i0) as f64)
    }

    /// The phrase grid when the music clearly shows one.
    pub fn phrase_grid(&self) -> Option<&PhraseGrid> {
        self.phrases.as_deref().filter(|g| g.confident)
    }

    /// Bar index (from the first downbeat) of a beat, if the beat is a downbeat.
    fn bar_of(&self, beat: i64) -> Option<usize> {
        let d = beat - self.downbeat_phase as i64;
        (d >= 0 && d % 4 == 0).then_some((d / 4) as usize)
    }

    /// Normalised (low, total) energy per bar for a mapping from master beats to source time.
    pub fn bar_energy(&self, src_at: impl Fn(f64) -> f64, bars: usize) -> Option<(Vec<f64>, Vec<f64>)> {
        let p = self.profile.as_ref()?;
        let mut low = Vec::with_capacity(bars);
        let mut total = Vec::with_capacity(bars);
        for k in 0..bars {
            let (l, t) = p.window(src_at(4.0 * k as f64), src_at(4.0 * (k + 1) as f64));
            low.push(l);
            total.push(t);
        }
        Some((low, total))
    }

    /// Linear trim gain for loudness matching (-9 dB .. +6 dB).
    pub fn trim(&self) -> f64 {
        let db = (TARGET_LOUDNESS_DB - self.loudness_db).clamp(-9.0, 6.0);
        10f64.powf(db / 20.0)
    }
}

/// Tempo relationship between two tracks.
#[derive(Debug, Clone, Copy)]
pub struct TempoMatch {
    /// Seconds of incoming audio per master beat during/after the overlap.
    pub in_period: f64,
    /// Incoming BPM multiplier used (0.5, 1, 2) when beat-matched.
    pub multiplier: f64,
    pub matched: bool,
}

pub fn tempo_match(out: &TrackTiming, inc: &TrackTiming) -> TempoMatch {
    let mut best = (1.0, f64::MAX);
    for m in [1.0, 0.5, 2.0] {
        let r = (inc.bpm * m / out.bpm).ln().abs();
        if r < best.1 {
            best = (m, r);
        }
    }
    let ratio = inc.bpm * best.0 / out.bpm;
    if out.bpm > 0.0 && inc.bpm > 0.0 && (ratio - 1.0).abs() <= MAX_STRETCH {
        TempoMatch { in_period: inc.period / best.0, multiplier: best.0, matched: true }
    } else {
        // Not beat-matchable within the stretch limit: incoming plays at its own speed.
        TempoMatch { in_period: out.period, multiplier: 1.0, matched: false }
    }
}

/// Where a transition starts in a track, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cue {
    /// Beat index in the track.
    pub beat: i64,
    /// On a phrase line of the track's detected phrase grid.
    pub phrase: bool,
    /// The outgoing cue is the start of the track's outro (the quiet tail is skipped).
    pub outro: bool,
}

/// Beats where the outgoing overlap may start: from `not_before` (or the trim start) to the
/// last beat that still lets the overlap end before the music does.
pub fn out_cue_range(out: &TrackTiming, bars: u32, not_before: f64) -> (i64, i64) {
    let nb = (bars * 4) as f64;
    let end = out.window().1.min(out.duration);
    let max_start = ((end - out.first_beat - (nb + 0.25) * out.period) / out.period).floor() as i64;
    let min_start = ((not_before.max(out.play_start) - out.first_beat) / out.period).ceil().max(0.0) as i64;
    (min_start, max_start)
}

/// Outgoing cue: where the overlap starts in the outgoing track.
///
/// With a detected phrase grid it sits on a phrase line: the start of the outro when the track
/// ends in a quieter tail that never comes back (mixing out there keeps the energy up instead of
/// playing a long drums-only outro solo), else the latest phrase line that lets the overlap end
/// before the music does. Without one, the latest 8/4/1-bar line counted from the first downbeat.
pub fn out_cue(out: &TrackTiming, bars: u32, not_before: f64) -> Cue {
    let nb = (bars * 4) as f64;
    // Finish the overlap where the music (or the trim) ends, not in a trailing silence / fade tail.
    let end = out.window().1.min(out.duration);
    let max_start = ((end - out.first_beat - (nb + 0.25) * out.period) / out.period).floor() as i64;
    let not_before = not_before.max(out.play_start);
    let min_start = ((not_before - out.first_beat) / out.period).ceil().max(0.0) as i64;
    let plain = |beat: i64| Cue { beat, phrase: false, outro: false };
    if max_start <= min_start {
        return plain(min_start.max(0));
    }
    let db = out.downbeat_phase as i64;
    if let Some(g) = out.phrase_grid().filter(|_| max_start >= db) {
        let first_bar = ((min_start - db).max(0) + 3) as usize / 4;
        let last_bar = ((max_start - db) / 4) as usize;
        // Bars that end before the music does.
        let end_bar = (((end - out.beat_time(db)) / (4.0 * out.period)).floor().max(0.0) as usize).min(g.bars());
        let lines = || (first_bar..=last_bar).filter(|&b| g.is_boundary(b));
        // Outros longer than 64 bars are rare; do not cut more than that.
        let outro = lines()
            .filter(|&b| b + 64 >= end_bar)
            .filter_map(|b| g.outro_drop(b, end_bar).map(|d| (b, d)))
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        if let Some((b, _)) = outro {
            return Cue { beat: db + 4 * b as i64, phrase: true, outro: true };
        }
        if let Some(b) = lines().next_back() {
            return Cue { beat: db + 4 * b as i64, phrase: true, outro: false };
        }
    }
    for (align, reach) in [(32i64, 64i64), (16, 48), (4, i64::MAX)] {
        if max_start < db {
            break;
        }
        let k = db + ((max_start - db) / align) * align;
        if k >= min_start && max_start - k <= reach {
            return plain(k);
        }
    }
    plain(max_start)
}

/// Default outgoing cue beat (see [`out_cue`]).
pub fn default_out_cue_beat(out: &TrackTiming, bars: u32, not_before: f64) -> i64 {
    out_cue(out, bars, not_before).beat
}

/// Incoming entry (before the user's slip offset): the first phrase line with music on it when
/// the track has a clear phrase grid (pickup bars before it are skipped so both tracks' phrases
/// line up), else its first downbeat with music (a silent lead-in is skipped).
pub fn in_start(inc: &TrackTiming) -> Cue {
    let mut k = inc.downbeat_phase as i64;
    let start = inc.window().0;
    let limit = if inc.play_start > 0.0 { inc.play_end } else { inc.duration * 0.5 };
    if inc.period <= 0.0 {
        return Cue { beat: k, phrase: false, outro: false };
    }
    while inc.beat_time(k) < start - 0.25 * inc.period && inc.beat_time(k + 4) < limit {
        k += 4;
    }
    if let Some(g) = inc.phrase_grid() {
        let first = inc.bar_of(k).unwrap_or(0);
        if let Some(b) = (first..first + g.length).find(|&b| g.is_boundary(b)) {
            let beat = inc.downbeat_phase as i64 + 4 * b as i64;
            if inc.beat_time(beat + 4) < limit {
                return Cue { beat, phrase: true, outro: false };
            }
        }
    }
    Cue { beat: k, phrase: false, outro: false }
}

/// Incoming entry beat (see [`in_start`]).
pub fn default_in_start_beat(inc: &TrackTiming) -> i64 {
    in_start(inc).beat
}

/// Vocal / lead level from which a bar counts as sung.
pub const VOCAL_ON: f64 = 0.3;

/// What the vocal check found for a transition.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VocalCheck {
    /// Both tracks have vocal data.
    pub checked: bool,
    /// Bars of the overlap in which both tracks sing.
    pub clash_bars: u32,
    /// The cue points were moved off the first choice to avoid (or reduce) a clash.
    pub avoided: bool,
}

/// Bars of the overlap where both tracks have vocals, for given cue beats.
fn clash_bars(out: &TrackTiming, inc: &TrackTiming, out_beat: i64, in_beat: i64, bars: u32, in_period: f64) -> u32 {
    let (o0, i0) = (out.beat_time(out_beat), inc.beat_time(in_beat));
    (0..bars)
        .filter(|&k| {
            let (a, b) = (4.0 * k as f64, 4.0 * (k + 1) as f64);
            let ov = out.vocal_level(o0 + a * out.period, o0 + b * out.period).unwrap_or(0.0);
            let iv = inc.vocal_level(i0 + a * in_period, i0 + b * in_period).unwrap_or(0.0);
            ov >= VOCAL_ON && iv >= VOCAL_ON
        })
        .count() as u32
}

/// Both cue points of a transition, chosen together.
///
/// Starts from [`out_cue`] (or the user's fixed outgoing cue) and [`in_start`]. When both tracks
/// would sing over each other during the overlap, it also tries mixing out up to three phrases
/// earlier and bringing the incoming track in up to two phrases later, and keeps the pair with
/// the least vocal overlap (small moves preferred). Without vocal data on both tracks the first
/// choice stands.
pub fn choose_cues(out: &TrackTiming, inc: &TrackTiming, bars: u32, not_before: f64, out_fixed: Option<i64>) -> (Cue, Cue, VocalCheck) {
    let nb = (bars * 4) as i64;
    let auto_out = out_cue(out, bars, not_before);
    let base_out = match out_fixed {
        Some(beat) => {
            // Keep a hand-placed cue where the overlap still fits the track.
            let (min_start, max_start) = out_cue_range(out, bars, not_before);
            let beat = beat.clamp(min_start, max_start.max(min_start));
            let phrase = out.phrase_grid().zip(out.bar_of(beat)).is_some_and(|(g, b)| g.is_boundary(b));
            Cue { beat, phrase, outro: false }
        }
        None => auto_out,
    };
    let base_in = in_start(inc);
    let tm = tempo_match(out, inc);
    let checked = out.vocals.is_some() && inc.vocals.is_some();
    let clash = |o: i64, i: i64| clash_bars(out, inc, o, i, bars, tm.in_period);
    let first = if checked { clash(base_out.beat, base_in.beat) } else { 0 };
    if !checked || first == 0 {
        return (base_out, base_in, VocalCheck { checked, clash_bars: first, avoided: false });
    }
    // Candidate lines: phrase lines when known, else 8-bar steps.
    let out_step = 4 * out.phrase_grid().map_or(8, |g| g.length) as i64;
    let in_step = 4 * inc.phrase_grid().map_or(8, |g| g.length) as i64;
    let min_out = ((not_before.max(out.play_start) - out.first_beat) / out.period).ceil().max(0.0) as i64;
    let in_limit = if inc.play_start > 0.0 { inc.play_end } else { inc.duration * 0.5 };
    let outs: Vec<i64> = if out_fixed.is_some() {
        vec![base_out.beat]
    } else {
        (0..4).map(|k| base_out.beat - k * out_step).filter(|&b| b >= min_out).collect()
    };
    let ins: Vec<i64> =
        (0..3).map(|k| base_in.beat + k * in_step).filter(|&b| k_ok(inc, b, nb, in_limit) || b == base_in.beat).collect();
    let mut best = (base_out.beat, base_in.beat, first, f64::MAX);
    for (oi, &o) in outs.iter().enumerate() {
        for (ii, &i) in ins.iter().enumerate() {
            let c = clash(o, i);
            let cost = 4.0 * c as f64 + 0.6 * oi as f64 + 0.9 * ii as f64;
            if cost < best.3 {
                best = (o, i, c, cost);
            }
        }
    }
    let (o, i, c, _) = best;
    let out_cue = if o == base_out.beat { base_out } else { Cue { beat: o, phrase: base_out.phrase, outro: false } };
    let in_cue = if i == base_in.beat { base_in } else { Cue { beat: i, phrase: base_in.phrase, outro: false } };
    (out_cue, in_cue, VocalCheck { checked, clash_bars: c, avoided: c < first })
}

/// The incoming overlap starting at `beat` ends before `limit` seconds.
fn k_ok(inc: &TrackTiming, beat: i64, overlap_beats: i64, limit: f64) -> bool {
    inc.beat_time(beat + overlap_beats) < limit
}

/// Resolved timing of one transition.
#[derive(Debug, Clone, PartialEq)]
pub struct TransitionGeometry {
    pub bars: u32,
    pub beats: f64,
    pub out_cue_beat: i64,
    pub out_cue: f64,
    pub in_cue: f64,
    pub p_out: f64,
    pub p_in: f64,
    pub bpm_start: f64,
    pub bpm_end: f64,
    pub matched: bool,
    /// Both cue points sit on phrase lines (before any slip).
    pub phrase_cues: bool,
    /// Length of the incoming track's phrases in beats (32 when unknown).
    pub phrase_beats: i32,
    /// The outgoing track is mixed out at the start of its outro.
    pub outro_cue: bool,
    /// Where Auto would put the outgoing cue (before any hand-placed one).
    pub auto_out_cue_beat: i64,
    pub vocal: VocalCheck,
}

impl TransitionGeometry {
    pub fn new(out: &TrackTiming, inc: &TrackTiming, spec: &TransitionSpec, not_before: f64) -> Self {
        let bars = snap_bars(spec.bars);
        let tm = tempo_match(out, inc);
        let (oc, ic, vocal) = choose_cues(out, inc, bars, not_before, spec.out_cue_beat);
        let in_cue = inc.beat_time(ic.beat) - spec.incoming_offset_beats as f64 * tm.in_period;
        Self {
            bars,
            beats: (bars * 4) as f64,
            out_cue_beat: oc.beat,
            out_cue: out.beat_time(oc.beat),
            in_cue,
            p_out: out.period,
            p_in: tm.in_period,
            bpm_start: 60.0 / out.period,
            bpm_end: 60.0 / tm.in_period,
            matched: tm.matched,
            phrase_cues: oc.phrase && ic.phrase,
            phrase_beats: inc.phrase_grid().map_or(32, |g| 4 * g.length as i32),
            outro_cue: oc.outro,
            auto_out_cue_beat: if spec.out_cue_beat.is_some() { out_cue(out, bars, not_before).beat } else { oc.beat },
            vocal,
        }
    }

    /// Whether the two tracks' phrases line up with the incoming track slipped by `slip` beats
    /// (a slip by whole bars keeps bar lines together but not phrase lines).
    pub fn phrase_aligned(&self, slip: i32) -> bool {
        self.phrase_cues && slip.rem_euclid(self.phrase_beats) == 0
    }

    pub fn bpm_at(&self, phi: f64) -> f64 {
        let t = (phi / self.beats).clamp(0.0, 1.0);
        self.bpm_start + (self.bpm_end - self.bpm_start) * t
    }

    pub fn out_src(&self, phi: f64) -> f64 {
        self.out_cue + phi * self.p_out
    }

    pub fn in_src(&self, phi: f64) -> f64 {
        self.in_cue + phi * self.p_in
    }

    fn slope(&self) -> f64 {
        (self.bpm_end - self.bpm_start) / self.beats
    }

    /// Seconds elapsed from the overlap start to master beat `phi` (0 ≤ phi ≤ beats).
    pub fn time_at(&self, phi: f64) -> f64 {
        let k = self.slope();
        if k.abs() < 1e-9 {
            phi * 60.0 / self.bpm_start
        } else {
            60.0 / k * ((self.bpm_start + k * phi) / self.bpm_start).ln()
        }
    }

    /// Inverse of [`time_at`].
    pub fn phi_at(&self, t: f64) -> f64 {
        let k = self.slope();
        if k.abs() < 1e-9 {
            t * self.bpm_start / 60.0
        } else {
            self.bpm_start * ((k * t / 60.0).exp() - 1.0) / k
        }
    }

    pub fn duration_secs(&self) -> f64 {
        self.time_at(self.beats)
    }
}

// ------------------------------------------------------------------------------------------------
// Presets
// ------------------------------------------------------------------------------------------------

fn n(x: f64, y: f64) -> CurveNode {
    CurveNode { x, y, step: false }
}

fn st(x: f64, y: f64) -> CurveNode {
    CurveNode { x, y, step: true }
}

fn flat(y: f64) -> Vec<CurveNode> {
    vec![n(0.0, y), n(1.0, y)]
}

/// New transitions start at four bars; pinch in the editor to change it.
pub const DEFAULT_BARS: u32 = 4;

/// [DEFAULT_BARS], halved while the overlap would not fit comfortably inside both tracks'
/// musical content (never below 2).
pub fn default_bars(out: &TrackTiming, inc: &TrackTiming) -> u32 {
    let len = |t: &TrackTiming| {
        let (a, b) = t.window();
        (b - a).clamp(1.0, t.duration.max(1.0))
    };
    let mut bars = DEFAULT_BARS;
    while bars > 2 {
        let secs = bars as f64 * 4.0 * out.period.max(inc.period);
        if secs <= 0.45 * len(out).min(len(inc)) {
            break;
        }
        bars /= 2;
    }
    bars
}

/// Points must have increasing x; later duplicates are dropped.
fn curve(points: &[(f64, f64, bool)]) -> Vec<CurveNode> {
    let mut out: Vec<CurveNode> = Vec::with_capacity(points.len());
    for &(x, y, step) in points {
        let x = x.clamp(0.0, 1.0);
        if out.last().is_some_and(|p| x <= p.x + 1e-6) {
            continue;
        }
        out.push(CurveNode { x, y: y.clamp(0.0, 1.0), step });
    }
    out
}

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 }
}

/// Bar (1..bars-1) at which the basslines swap. With energy data the swap follows the music:
/// where the incoming bass enters and/or the outgoing bass drops out, preferring phrase lines
/// near the middle. Without it, the middle bar.
pub fn choose_swap_bar(bars: usize, energy: Option<(&[f64], &[f64])>) -> usize {
    if bars <= 2 {
        return 1;
    }
    let centre = bars / 2;
    let Some((out_low, in_low)) = energy else { return centre };
    let align = if bars >= 8 { 2 } else { 1 };
    let mut best = (centre, f64::MIN);
    for s in (1..bars).filter(|s| s % align == 0) {
        let after = s..(s + 2).min(bars);
        let before = s.saturating_sub(2)..s;
        let in_after = mean(&in_low[after.clone()]);
        let in_before = mean(&in_low[before.clone()]);
        let out_before = mean(&out_low[before]);
        let out_after = mean(&out_low[after]);
        let mut score = 0.9 * (in_after - in_before).max(-0.5) + 0.5 * (out_before - out_after) + 0.3 * in_after
            - 1.4 * (s as f64 / bars as f64 - 0.5).abs();
        if s % 4 == 0 {
            score += 0.15;
        }
        if score > best.1 + 1e-9 {
            best = (s, score);
        }
    }
    best.0
}

/// The ✦ Auto transition, calibrated to the pair:
///
/// * **Bass swap** on the bar chosen by [`choose_swap_bar`]; a 2-beat blend for harmonic matches,
///   a hard 90° step otherwise so two basslines never overlap.
/// * **Incoming volume**: a sparse intro (drums only) comes in at full level early; a dense one is
///   eased in under the outgoing track; on a key clash it stays out until two bars before the swap.
/// * **Outgoing volume**: a thin outro is held longer; a dense one drops quickly after the swap;
///   on a clash it is gone two bars after the swap.
/// * **Vocals**: when both tracks would still sing over each other (see [`choose_cues`]), the
///   incoming track waits until a bar before the swap and the outgoing one is gone a bar after it.
/// * **Filters**: the outgoing track is thinned with a high-pass sweep whose depth grows with the
///   tempo gap (and key clash); a clashing incoming track is low-passed until the swap to keep
///   its harmony out of the way; a big tempo gap high-passes the incoming intro slightly.
pub fn auto_curves(out: &TrackTiming, inc: &TrackTiming, bars: u32, offset: i32) -> (DeckCurves, DeckCurves) {
    auto_curves_at(out, inc, bars, offset, None)
}

/// [`auto_curves`] for a transition whose outgoing cue may be placed by hand. When both tracks
/// still sing over each other, the blend is tightened so the voices share at most about two bars.
pub fn auto_curves_at(
    out: &TrackTiming,
    inc: &TrackTiming,
    bars: u32,
    offset: i32,
    out_cue_beat: Option<i64>,
) -> (DeckCurves, DeckCurves) {
    let bars = snap_bars(bars);
    let b = bars as usize;
    let compat = camelot_score(&out.camelot, &inc.camelot);
    let delta = tempo_distance(out.bpm, inc.bpm);
    let clash = compat < 55.0;
    let probe = TransitionSpec {
        bars,
        preset: TransitionPreset::Auto,
        incoming_offset_beats: offset,
        outgoing: DeckCurves::default(),
        incoming: DeckCurves::default(),
        out_cue_beat,
    };
    let geo = TransitionGeometry::new(out, inc, &probe, 0.0);
    let vocal_clash = geo.vocal.clash_bars > 0;
    let energy = match (out.bar_energy(|p| geo.out_src(p), b), inc.bar_energy(|p| geo.in_src(p), b)) {
        (Some(o), Some(i)) => Some((o, i)),
        _ => None,
    };
    let swap = choose_swap_bar(b, energy.as_ref().map(|((ol, _), (il, _))| (ol.as_slice(), il.as_slice())));
    let xs = swap as f64 / b as f64;
    let bar = 1.0 / b as f64;
    let (in_dense, out_tail) = match &energy {
        Some(((_, ot), (_, it))) => (mean(&it[..swap]), mean(&ot[swap..])),
        None => (1.0, 1.0),
    };

    let in_vol = if clash {
        curve(&[(0.0, 0.0, false), ((xs - 2.0 * bar).max(0.0), 0.0, false), (xs, 1.0, false), (1.0, 1.0, false)])
    } else if vocal_clash {
        curve(&[(0.0, 0.0, false), ((xs - bar).max(0.0), 0.0, false), (xs, 1.0, false), (1.0, 1.0, false)])
    } else if in_dense < 0.55 {
        curve(&[(0.0, 0.0, false), ((xs * 0.4).max(bar.min(xs)), 1.0, false), (1.0, 1.0, false)])
    } else {
        curve(&[(0.0, 0.0, false), (xs * 0.75, 0.8, false), (xs, 1.0, false), (1.0, 1.0, false)])
    };
    let out_vol = if clash {
        curve(&[(0.0, 1.0, false), (xs, 1.0, false), ((xs + 2.0 * bar).min(1.0), 0.0, false), (1.0, 0.0, false)])
    } else if vocal_clash {
        curve(&[(0.0, 1.0, false), (xs, 1.0, false), ((xs + bar).min(1.0), 0.0, false), (1.0, 0.0, false)])
    } else if out_tail < 0.55 {
        curve(&[(0.0, 1.0, false), (xs, 1.0, false), (xs + 0.5 * (1.0 - xs), 0.85, false), (1.0, 0.0, false)])
    } else {
        curve(&[(0.0, 1.0, false), (xs, 1.0, false), (xs + 0.35 * (1.0 - xs), 0.6, false), (1.0, 0.0, false)])
    };

    let (out_eq, in_eq) = if compat >= 85.0 {
        let w = (2.0 / (b * 4) as f64).min(bar);
        (
            curve(&[(0.0, 1.0, false), (xs - w / 2.0, 1.0, false), (xs + w / 2.0, 0.0, false), (1.0, 0.0, false)]),
            curve(&[(0.0, 0.0, false), (xs - w / 2.0, 0.0, false), (xs + w / 2.0, 1.0, false), (1.0, 1.0, false)]),
        )
    } else {
        (
            curve(&[(0.0, 1.0, true), (xs, 0.0, false), (1.0, 0.0, false)]),
            curve(&[(0.0, 0.0, true), (xs, 1.0, false), (1.0, 1.0, false)]),
        )
    };

    let depth = (0.10 + delta / 30.0 + if clash { 0.12 } else { 0.0 }).clamp(0.10, 0.42);
    let out_fx = curve(&[(0.0, 0.5, false), (xs, 0.5, false), (1.0, 0.5 + depth, false)]);
    let in_fx = if clash {
        curve(&[(0.0, 0.28, false), (xs, 0.5, false), (1.0, 0.5, false)])
    } else if delta > 2.0 {
        curve(&[(0.0, 0.5 + depth * 0.5, false), (xs, 0.5, false), (1.0, 0.5, false)])
    } else {
        flat(NEUTRAL_FX)
    };
    (
        DeckCurves { volume: out_vol, eq: out_eq, fx: out_fx },
        DeckCurves { volume: in_vol, eq: in_eq, fx: in_fx },
    )
}

/// Build the curves for a preset. `Custom` returns neutral curves (callers keep user curves).
pub fn preset_curves(
    preset: TransitionPreset,
    out: &TrackTiming,
    inc: &TrackTiming,
    bars: u32,
    offset: i32,
    out_cue_beat: Option<i64>,
) -> (DeckCurves, DeckCurves) {
    match preset {
        TransitionPreset::Fade => (
            DeckCurves { volume: vec![n(0.0, 1.0), n(1.0, 0.0)], eq: flat(NEUTRAL_EQ), fx: flat(NEUTRAL_FX) },
            DeckCurves { volume: vec![n(0.0, 0.0), n(1.0, 1.0)], eq: flat(NEUTRAL_EQ), fx: flat(NEUTRAL_FX) },
        ),
        TransitionPreset::Rise => (
            DeckCurves {
                volume: vec![n(0.0, 1.0), n(0.5, 1.0), n(1.0, 0.0)],
                eq: vec![st(0.0, 1.0), n(0.5, 0.0), n(1.0, 0.0)],
                fx: vec![n(0.0, 0.5), n(0.5, 0.92), n(1.0, 0.92)],
            },
            DeckCurves {
                volume: vec![n(0.0, 0.0), n(0.5, 1.0), n(1.0, 1.0)],
                eq: vec![st(0.0, 0.0), n(0.5, 1.0), n(1.0, 1.0)],
                fx: flat(NEUTRAL_FX),
            },
        ),
        TransitionPreset::Auto => auto_curves_at(out, inc, bars, offset, out_cue_beat),
        TransitionPreset::Custom => (neutral_curves(), neutral_curves()),
    }
}

pub fn neutral_curves() -> DeckCurves {
    DeckCurves { volume: flat(NEUTRAL_VOLUME), eq: flat(NEUTRAL_EQ), fx: flat(NEUTRAL_FX) }
}

pub fn build_spec(preset: TransitionPreset, out: &TrackTiming, inc: &TrackTiming, bars: u32, offset: i32) -> TransitionSpec {
    build_spec_at(preset, out, inc, bars, offset, None)
}

/// [`build_spec`] with an optional hand-placed outgoing cue (Auto shapes its curves for it).
pub fn build_spec_at(
    preset: TransitionPreset,
    out: &TrackTiming,
    inc: &TrackTiming,
    bars: u32,
    offset: i32,
    out_cue_beat: Option<i64>,
) -> TransitionSpec {
    let bars = snap_bars(bars);
    let (o, i) = preset_curves(preset, out, inc, bars, offset, out_cue_beat);
    TransitionSpec { bars, preset, incoming_offset_beats: offset, outgoing: o, incoming: i, out_cue_beat }
}

pub fn default_spec(out: &TrackTiming, inc: &TrackTiming) -> TransitionSpec {
    build_spec(TransitionPreset::Auto, out, inc, default_bars(out, inc), 0)
}

/// Clamp and normalise a user-supplied spec.
pub fn sanitize_spec(mut spec: TransitionSpec) -> TransitionSpec {
    spec.bars = snap_bars(spec.bars);
    spec.incoming_offset_beats = spec.incoming_offset_beats.clamp(-256, 256);
    for curves in [&mut spec.outgoing, &mut spec.incoming] {
        normalize_curve(&mut curves.volume, NEUTRAL_VOLUME);
        normalize_curve(&mut curves.eq, NEUTRAL_EQ);
        normalize_curve(&mut curves.fx, NEUTRAL_FX);
    }
    spec
}

pub fn deck_params(curves: &DeckCurves, x: f64) -> DeckParams {
    DeckParams {
        volume: eval_curve(&curves.volume, x, NEUTRAL_VOLUME),
        eq: eval_curve(&curves.eq, x, NEUTRAL_EQ),
        fx: eval_curve(&curves.fx, x, NEUTRAL_FX),
    }
}

// ------------------------------------------------------------------------------------------------
// Mix plans
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PlanTrack {
    pub track_id: i64,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub timing: TrackTiming,
}

#[derive(Debug, Clone)]
pub struct PlanTransition {
    pub spec: TransitionSpec,
    pub geo: TransitionGeometry,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Segment {
    /// One track alone, source seconds `start..end`.
    Solo { track: usize, start: f64, end: f64 },
    /// Transition `transition` between tracks `transition` and `transition + 1`.
    Overlap { transition: usize },
}

#[derive(Debug, Clone)]
pub struct MixPlan {
    pub tracks: Vec<PlanTrack>,
    pub transitions: Vec<PlanTransition>,
    pub segments: Vec<Segment>,
    /// Mix time at which each segment starts.
    pub segment_starts: Vec<f64>,
}

impl MixPlan {
    /// Whole-playlist plan. `specs[i]` is the transition from track i to i+1.
    pub fn playlist(tracks: Vec<PlanTrack>, specs: Vec<TransitionSpec>) -> MixPlan {
        assert!(tracks.is_empty() || specs.len() + 1 == tracks.len(), "one transition per adjacent pair");
        let mut transitions = Vec::with_capacity(specs.len());
        let mut segments = Vec::new();
        let mut solo_start = tracks.first().map(|t| t.timing.play_start).unwrap_or(0.0);
        for (i, spec) in specs.into_iter().enumerate() {
            let spec = sanitize_spec(spec);
            let out = &tracks[i].timing;
            let inc = &tracks[i + 1].timing;
            let geo = TransitionGeometry::new(out, inc, &spec, solo_start);
            if geo.out_cue > solo_start {
                segments.push(Segment::Solo { track: i, start: solo_start, end: geo.out_cue });
            }
            segments.push(Segment::Overlap { transition: i });
            solo_start = geo.in_src(geo.beats).max(0.0);
            transitions.push(PlanTransition { spec, geo });
        }
        if let Some(last) = tracks.last() {
            let end = last.timing.play_end.min(last.timing.duration);
            if end > solo_start {
                segments.push(Segment::Solo { track: tracks.len() - 1, start: solo_start, end });
            }
        }
        let mut plan = MixPlan { tracks, transitions, segments, segment_starts: Vec::new() };
        plan.compute_starts();
        plan
    }

    /// Plain back-to-back playback (Mix off): every track in full, no overlaps or tempo changes.
    pub fn sequential(tracks: Vec<PlanTrack>) -> MixPlan {
        let segments = tracks
            .iter()
            .enumerate()
            .map(|(i, t)| Segment::Solo { track: i, start: t.timing.play_start, end: t.timing.play_end.min(t.timing.duration) })
            .collect();
        let mut plan = MixPlan { tracks, transitions: Vec::new(), segments, segment_starts: Vec::new() };
        plan.compute_starts();
        plan
    }

    /// Two-track plan containing only the overlap (transition audition loop).
    pub fn audition(out: PlanTrack, inc: PlanTrack, spec: TransitionSpec) -> MixPlan {
        let spec = sanitize_spec(spec);
        let geo = TransitionGeometry::new(&out.timing, &inc.timing, &spec, 0.0);
        let mut plan = MixPlan {
            tracks: vec![out, inc],
            transitions: vec![PlanTransition { spec, geo }],
            segments: vec![Segment::Overlap { transition: 0 }],
            segment_starts: Vec::new(),
        };
        plan.compute_starts();
        plan
    }

    fn compute_starts(&mut self) {
        let mut t = 0.0;
        self.segment_starts = self
            .segments
            .iter()
            .map(|s| {
                let start = t;
                t += self.segment_duration(s);
                start
            })
            .collect();
    }

    pub fn segment_duration(&self, seg: &Segment) -> f64 {
        match *seg {
            Segment::Solo { start, end, .. } => (end - start).max(0.0),
            Segment::Overlap { transition } => self.transitions[transition].geo.duration_secs(),
        }
    }

    pub fn total_duration(&self) -> f64 {
        match (self.segments.last(), self.segment_starts.last()) {
            (Some(s), Some(&start)) => start + self.segment_duration(s),
            _ => 0.0,
        }
    }

    /// Mix time at which each track first becomes audible.
    pub fn track_start_times(&self) -> Vec<f64> {
        let mut out = vec![0.0; self.tracks.len()];
        let mut seen = vec![false; self.tracks.len()];
        for (seg, &start) in self.segments.iter().zip(&self.segment_starts) {
            let track = match *seg {
                Segment::Overlap { transition } => transition + 1,
                Segment::Solo { track, .. } => track,
            };
            if track < out.len() && !seen[track] {
                seen[track] = true;
                out[track] = start;
            }
        }
        out
    }

    /// Mix time of a cursor.
    pub fn mix_time(&self, c: Cursor) -> f64 {
        let Some(seg) = self.segments.get(c.segment) else { return self.total_duration() };
        let base = self.segment_starts[c.segment];
        match *seg {
            Segment::Solo { start, .. } => base + (c.local - start).max(0.0),
            Segment::Overlap { transition } => {
                let geo = &self.transitions[transition].geo;
                base + geo.time_at(c.local.clamp(0.0, geo.beats))
            }
        }
    }

    /// Cursor at a mix time.
    pub fn cursor_at(&self, t: f64) -> Cursor {
        let t = t.max(0.0);
        for (i, seg) in self.segments.iter().enumerate() {
            let start = self.segment_starts[i];
            let dur = self.segment_duration(seg);
            if t < start + dur || i + 1 == self.segments.len() {
                let local_t = (t - start).clamp(0.0, dur);
                return match *seg {
                    Segment::Solo { start: s, .. } => Cursor { segment: i, local: s + local_t },
                    Segment::Overlap { transition } => {
                        Cursor { segment: i, local: self.transitions[transition].geo.phi_at(local_t) }
                    }
                };
            }
        }
        Cursor { segment: 0, local: 0.0 }
    }

    /// Cursor at the point where track `index` becomes audible.
    pub fn cursor_for_track(&self, index: usize) -> Cursor {
        let starts = self.track_start_times();
        self.cursor_at(starts.get(index).copied().unwrap_or(0.0))
    }
}

// ------------------------------------------------------------------------------------------------
// Renderer
// ------------------------------------------------------------------------------------------------

/// Supplies decoded tracks (engine sample rate, stereo) to the renderer.
pub trait TrackProvider {
    /// The decoded audio for plan track `index`, or `None` while it is still loading.
    fn audio(&mut self, index: usize) -> Option<Arc<DecodedAudio>>;
    /// Tracks the renderer needs now or soon (prefetch / eviction hint).
    fn want(&mut self, indices: &[usize]);
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cursor {
    pub segment: usize,
    /// Solo: source seconds. Overlap: master beats since the overlap start.
    pub local: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderOutcome {
    Rendered,
    Buffering,
    Finished,
}

/// Where the renderer is, for UI reporting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderPosition {
    pub cursor: Cursor,
    /// The audibly dominant track.
    pub track: usize,
    pub track_secs: f64,
    pub transition: Option<usize>,
    /// Progress through the current overlap, 0..1.
    pub overlap_progress: f64,
    pub mix_secs: f64,
}

/// Silence everything outside a track's trim window, with 10 ms fades at its edges.
/// `src0` is the source time of the first sample and `step` the source seconds per sample.
fn gate(l: &mut [f32], r: &mut [f32], src0: f64, step: f64, start: f64, end: f64) {
    const FADE: f64 = 0.010;
    let last = src0 + step * l.len() as f64;
    if src0 >= start + FADE && last <= end - FADE {
        return;
    }
    for i in 0..l.len().min(r.len()) {
        let t = src0 + step * i as f64;
        let g = ((t - start) / FADE).clamp(0.0, 1.0).min(((end - t) / FADE).clamp(0.0, 1.0)) as f32;
        l[i] *= g;
        r[i] *= g;
    }
}

struct Deck {
    track: Option<usize>,
    wsola: Wsola,
    chain: DeckChain,
    l: Vec<f32>,
    r: Vec<f32>,
}

impl Deck {
    fn new(sr: u32) -> Self {
        let wsola = Wsola::new(sr);
        let hop = wsola.hop();
        Self { track: None, wsola, chain: DeckChain::new(sr), l: vec![0.0; hop], r: vec![0.0; hop] }
    }

    fn load(&mut self, track: usize, trim: f64) {
        if self.track != Some(track) {
            self.track = Some(track);
            self.wsola.clear();
            self.chain.reset();
            self.chain.trim = trim;
        }
    }

    fn idle(&mut self) {
        if self.track.is_some() {
            self.track = None;
            self.wsola.clear();
            self.chain.reset();
        }
    }
}

pub struct MixRenderer {
    sr: u32,
    plan: Arc<MixPlan>,
    cursor: Cursor,
    looping: bool,
    decks: [Deck; 2],
    limiter: Limiter,
    hop: usize,
    finished: bool,
    mix_l: Vec<f32>,
    mix_r: Vec<f32>,
}

impl MixRenderer {
    pub fn new(sample_rate: u32, plan: Arc<MixPlan>, cursor: Cursor, looping: bool) -> Self {
        let decks = [Deck::new(sample_rate), Deck::new(sample_rate)];
        let hop = decks[0].wsola.hop();
        let finished = plan.segments.is_empty();
        Self {
            sr: sample_rate,
            plan,
            cursor,
            looping,
            decks,
            limiter: Limiter::new(sample_rate),
            hop,
            finished,
            mix_l: vec![0.0; hop],
            mix_r: vec![0.0; hop],
        }
    }

    /// Push the limiter's look-ahead out as interleaved stereo (end of an offline render).
    pub fn drain_limiter(&mut self) -> Vec<f32> {
        let n = self.limiter.latency();
        let (mut l, mut r) = (vec![0.0f32; n], vec![0.0f32; n]);
        self.limiter.process(&mut l, &mut r);
        l.iter().zip(&r).flat_map(|(a, b)| [*a, *b]).collect()
    }

    /// Frames produced per `render` call.
    pub fn chunk_frames(&self) -> usize {
        self.hop
    }

    pub fn plan(&self) -> &Arc<MixPlan> {
        &self.plan
    }

    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn limiter_latency(&self) -> usize {
        self.limiter.latency()
    }

    /// Jump to a new position; both decks crossfade into the new material.
    pub fn seek(&mut self, cursor: Cursor) {
        let max = self.plan.segments.len();
        self.cursor = Cursor { segment: cursor.segment.min(max.saturating_sub(1)), local: cursor.local };
        self.finished = max == 0;
        for d in &mut self.decks {
            d.wsola.reset();
        }
    }

    /// Replace the plan while playing (live curve / offset / bar edits). Decks whose source
    /// position moved are re-seeked with a short crossfade; everything else continues seamlessly.
    pub fn set_plan(&mut self, plan: Arc<MixPlan>) {
        if let (Some(Segment::Overlap { transition }), Some(Segment::Overlap { transition: nt })) =
            (self.plan.segments.get(self.cursor.segment), plan.segments.get(self.cursor.segment))
        {
            let old = &self.plan.transitions[*transition].geo;
            let new = &plan.transitions[*nt].geo;
            let progress = self.cursor.local / old.beats;
            let phi = progress * new.beats;
            let tol = 1.0 / self.sr as f64;
            if (old.out_src(self.cursor.local) - new.out_src(phi)).abs() > tol {
                self.decks[*nt % 2].wsola.reset();
            }
            if (old.in_src(self.cursor.local) - new.in_src(phi)).abs() > tol {
                self.decks[(*nt + 1) % 2].wsola.reset();
            }
            self.cursor.local = phi;
        }
        if self.cursor.segment >= plan.segments.len() {
            self.cursor = Cursor { segment: plan.segments.len().saturating_sub(1), local: 0.0 };
        }
        self.finished = plan.segments.is_empty();
        self.plan = plan;
    }

    pub fn position(&self) -> RenderPosition {
        let plan = &self.plan;
        let c = self.cursor;
        let mix_secs = plan.mix_time(c);
        match plan.segments.get(c.segment) {
            Some(&Segment::Solo { track, .. }) => RenderPosition {
                cursor: c,
                track,
                track_secs: c.local,
                transition: None,
                overlap_progress: 0.0,
                mix_secs,
            },
            Some(&Segment::Overlap { transition }) => {
                let geo = &plan.transitions[transition].geo;
                let progress = (c.local / geo.beats).clamp(0.0, 1.0);
                let (track, secs) =
                    if progress < 0.5 { (transition, geo.out_src(c.local)) } else { (transition + 1, geo.in_src(c.local)) };
                RenderPosition { cursor: c, track, track_secs: secs, transition: Some(transition), overlap_progress: progress, mix_secs }
            }
            None => RenderPosition {
                cursor: c,
                track: plan.tracks.len().saturating_sub(1),
                track_secs: plan.tracks.last().map(|t| t.timing.duration).unwrap_or(0.0),
                transition: None,
                overlap_progress: 0.0,
                mix_secs,
            },
        }
    }

    fn wanted(&self) -> Vec<usize> {
        match self.plan.segments.get(self.cursor.segment) {
            Some(&Segment::Solo { track, .. }) => {
                let mut v = vec![track];
                if track + 1 < self.plan.tracks.len() {
                    v.push(track + 1);
                }
                v
            }
            Some(&Segment::Overlap { transition }) => {
                let mut v = vec![transition, transition + 1];
                if transition + 2 < self.plan.tracks.len() {
                    v.push(transition + 2);
                }
                v
            }
            None => Vec::new(),
        }
    }

    /// Render one chunk (`chunk_frames()` stereo frames, interleaved) into `out`.
    pub fn render(&mut self, provider: &mut dyn TrackProvider, out: &mut [f32]) -> RenderOutcome {
        let hop = self.hop;
        debug_assert!(out.len() >= hop * 2);
        out[..hop * 2].iter_mut().for_each(|v| *v = 0.0);
        if self.finished {
            return RenderOutcome::Finished;
        }
        provider.want(&self.wanted());
        let plan = self.plan.clone();
        let sr = self.sr as f64;
        let seg = plan.segments[self.cursor.segment];

        match seg {
            Segment::Solo { track, end, .. } => {
                let Some(audio) = provider.audio(track) else { return RenderOutcome::Buffering };
                let d = track % 2;
                self.decks[d].load(track, plan.tracks[track].timing.trim());
                self.decks[1 - d].idle();
                let deck = &mut self.decks[d];
                deck.wsola.process(Some(&audio), self.cursor.local * sr, &mut deck.l, &mut deck.r);
                let t = &plan.tracks[track].timing;
                gate(&mut deck.l, &mut deck.r, self.cursor.local, 1.0 / sr, t.play_start, t.play_end);
                deck.chain.process(&mut deck.l, &mut deck.r, |_| DeckParams::NEUTRAL);
                for i in 0..hop {
                    out[2 * i] = deck.l[i];
                    out[2 * i + 1] = deck.r[i];
                }
                let local = self.cursor.local + hop as f64 / sr;
                if local >= end {
                    self.advance_from_solo(local);
                } else {
                    self.cursor.local = local;
                }
            }
            Segment::Overlap { transition } => {
                let (Some(out_audio), Some(in_audio)) = (provider.audio(transition), provider.audio(transition + 1)) else {
                    return RenderOutcome::Buffering;
                };
                let pt = &plan.transitions[transition];
                let geo = &pt.geo;
                let (d_out, d_in) = (transition % 2, (transition + 1) % 2);
                self.decks[d_out].load(transition, plan.tracks[transition].timing.trim());
                self.decks[d_in].load(transition + 1, plan.tracks[transition + 1].timing.trim());

                let phi0 = self.cursor.local;
                let dphi0 = geo.bpm_at(phi0) / (60.0 * sr);
                let dphi = geo.bpm_at(phi0 + dphi0 * hop as f64 / 2.0) / (60.0 * sr);
                let beats = geo.beats;
                {
                    let deck = &mut self.decks[d_out];
                    deck.wsola.process(Some(&out_audio), geo.out_src(phi0) * sr, &mut deck.l, &mut deck.r);
                    let t = &plan.tracks[transition].timing;
                    gate(&mut deck.l, &mut deck.r, geo.out_src(phi0), geo.p_out * dphi, t.play_start, t.play_end);
                    let curves = &pt.spec.outgoing;
                    deck.chain.process(&mut deck.l, &mut deck.r, |off| deck_params(curves, (phi0 + off as f64 * dphi) / beats));
                }
                {
                    let deck = &mut self.decks[d_in];
                    deck.wsola.process(Some(&in_audio), geo.in_src(phi0) * sr, &mut deck.l, &mut deck.r);
                    let t = &plan.tracks[transition + 1].timing;
                    gate(&mut deck.l, &mut deck.r, geo.in_src(phi0), geo.p_in * dphi, t.play_start, t.play_end);
                    let curves = &pt.spec.incoming;
                    deck.chain.process(&mut deck.l, &mut deck.r, |off| deck_params(curves, (phi0 + off as f64 * dphi) / beats));
                }
                let (a, b) = (&self.decks[0], &self.decks[1]);
                for i in 0..hop {
                    out[2 * i] = a.l[i] + b.l[i];
                    out[2 * i + 1] = a.r[i] + b.r[i];
                }
                let phi1 = phi0 + dphi * hop as f64;
                if phi1 >= beats {
                    if self.looping {
                        self.cursor.local = (phi1 - beats).min(beats);
                        for d in &mut self.decks {
                            d.wsola.reset();
                        }
                    } else {
                        let local = geo.in_src(phi1);
                        self.decks[d_out].idle();
                        self.cursor.segment += 1;
                        self.cursor.local = local;
                        if self.cursor.segment >= plan.segments.len() {
                            self.finished = true;
                        }
                    }
                } else {
                    self.cursor.local = phi1;
                }
            }
        }

        for i in 0..hop {
            self.mix_l[i] = out[2 * i];
            self.mix_r[i] = out[2 * i + 1];
        }
        self.limiter.process(&mut self.mix_l, &mut self.mix_r);
        for i in 0..hop {
            out[2 * i] = self.mix_l[i];
            out[2 * i + 1] = self.mix_r[i];
        }
        RenderOutcome::Rendered
    }

    fn advance_from_solo(&mut self, local: f64) {
        let next = self.cursor.segment + 1;
        match self.plan.segments.get(next) {
            Some(&Segment::Overlap { transition }) => {
                let geo = &self.plan.transitions[transition].geo;
                self.cursor = Cursor { segment: next, local: ((local - geo.out_cue) / geo.p_out).max(0.0) };
            }
            Some(&Segment::Solo { start, .. }) => {
                self.cursor = Cursor { segment: next, local: start };
            }
            None => {
                self.cursor.local = local;
                self.finished = true;
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;

    pub fn timing(bpm: f64, duration: f64, camelot: &str) -> TrackTiming {
        TrackTiming {
            duration,
            bpm,
            period: 60.0 / bpm,
            first_beat: 0.1,
            downbeat_phase: 1,
            camelot: camelot.into(),
            loudness_db: TARGET_LOUDNESS_DB,
            content_start: 0.0,
            content_end: duration,
            profile: None,
            phrases: None,
            vocals: None,
            play_start: 0.0,
            play_end: duration,
        }
    }

    pub fn plan_track(id: i64, t: TrackTiming) -> PlanTrack {
        PlanTrack { track_id: id, path: format!("/tmp/{id}.wav"), title: format!("T{id}"), artist: "A".into(), timing: t }
    }

    #[test]
    fn tempo_match_handles_half_time_and_limits() {
        let a = timing(78.0, 200.0, "8A");
        let b = timing(156.0, 200.0, "8A");
        let m = tempo_match(&a, &b);
        assert!(m.matched);
        assert_eq!(m.multiplier, 0.5);
        assert!((m.in_period - 60.0 / 78.0).abs() < 1e-9);
        let c = timing(100.0, 200.0, "8A");
        let d = timing(140.0, 200.0, "8A");
        assert!(!tempo_match(&c, &d).matched);
    }

    #[test]
    fn geometry_ramps_tempo_and_keeps_decks_locked() {
        let a = timing(124.0, 240.0, "8A");
        let b = timing(128.0, 240.0, "9A");
        let spec = build_spec(TransitionPreset::Auto, &a, &b, 8, 0);
        let g = TransitionGeometry::new(&a, &b, &spec, 0.0);
        assert_eq!(g.beats, 32.0);
        assert!(g.matched);
        // Cue sits on a downbeat and the overlap ends before the outgoing track does.
        assert_eq!((g.out_cue_beat - a.downbeat_phase as i64) % 4, 0);
        assert!(g.out_src(g.beats) < a.duration);
        // Deck rates: outgoing starts at 1.0, incoming ends at 1.0.
        assert!((g.p_out * g.bpm_at(0.0) / 60.0 - 1.0).abs() < 1e-12);
        assert!((g.p_in * g.bpm_at(g.beats) / 60.0 - 1.0).abs() < 1e-12);
        // Time <-> beat mapping round-trips; duration lies between the two constant-tempo bounds.
        let d = g.duration_secs();
        assert!(d < 32.0 * 60.0 / 124.0 && d > 32.0 * 60.0 / 128.0);
        for phi in [0.0, 5.5, 17.0, 32.0] {
            assert!((g.phi_at(g.time_at(phi)) - phi).abs() < 1e-9);
        }
        // Incoming starts on its first downbeat; slipping by +2 beats enters 2 beats earlier in B.
        assert!((g.in_cue - b.beat_time(1)).abs() < 1e-12);
        let mut slipped = spec.clone();
        slipped.incoming_offset_beats = 2;
        let g2 = TransitionGeometry::new(&a, &b, &slipped, 0.0);
        assert!((g.in_cue - g2.in_cue - 2.0 * b.period).abs() < 1e-12);
    }

    #[test]
    fn presets_shape_curves() {
        let a = timing(124.0, 240.0, "8A");
        let b = timing(126.0, 240.0, "8A");
        let fade = build_spec(TransitionPreset::Fade, &a, &b, 8, 0);
        let p = deck_params(&fade.outgoing, 0.5);
        let q = deck_params(&fade.incoming, 0.5);
        assert!((p.volume - 0.5).abs() < 1e-9 && (q.volume - 0.5).abs() < 1e-9);
        assert_eq!(p.eq, 1.0);
        assert_eq!(p.fx, 0.5);

        let rise = build_spec(TransitionPreset::Rise, &a, &b, 8, 0);
        assert_eq!(deck_params(&rise.outgoing, 0.499).eq, 1.0);
        assert_eq!(deck_params(&rise.outgoing, 0.5).eq, 0.0);
        assert_eq!(deck_params(&rise.incoming, 0.499).eq, 0.0);
        assert_eq!(deck_params(&rise.incoming, 0.5).eq, 1.0);
        assert!(deck_params(&rise.outgoing, 0.5).fx > 0.9);

        let auto = build_spec(TransitionPreset::Auto, &a, &b, 8, 0);
        assert_eq!(deck_params(&auto.outgoing, 0.0).volume, 1.0);
        assert_eq!(deck_params(&auto.outgoing, 1.0).volume, 0.0);
        assert_eq!(deck_params(&auto.incoming, 1.0).volume, 1.0);
        assert!(deck_params(&auto.outgoing, 1.0).fx > 0.5, "subtle high-pass on the way out");
        // A clash gets a hard step swap.
        let c = timing(126.0, 240.0, "2B");
        let clash = build_spec(TransitionPreset::Auto, &a, &c, 8, 0);
        assert!(clash.outgoing.eq[0].step);
    }

    #[test]
    fn playlist_plan_chains_segments() {
        let tracks = vec![
            plan_track(1, timing(124.0, 180.0, "8A")),
            plan_track(2, timing(126.0, 200.0, "9A")),
            plan_track(3, timing(128.0, 150.0, "9A")),
        ];
        let specs = vec![
            build_spec(TransitionPreset::Auto, &tracks[0].timing, &tracks[1].timing, 8, 0),
            build_spec(TransitionPreset::Fade, &tracks[1].timing, &tracks[2].timing, 4, 0),
        ];
        let plan = MixPlan::playlist(tracks, specs);
        assert_eq!(plan.segments.len(), 5);
        assert!(matches!(plan.segments[1], Segment::Overlap { transition: 0 }));
        if let Segment::Solo { start, .. } = plan.segments[2] {
            assert!((start - plan.transitions[0].geo.in_src(32.0)).abs() < 1e-9);
        } else {
            panic!("expected solo");
        }
        let total = plan.total_duration();
        let naive: f64 = 180.0 + 200.0 + 150.0;
        assert!(total < naive && total > 400.0, "total {total}");
        let starts = plan.track_start_times();
        assert_eq!(starts[0], 0.0);
        assert!(starts[1] > 100.0 && starts[2] > starts[1]);
        for t in [0.0, 50.0, starts[1] + 3.0, starts[2] + 1.0, total - 1.0] {
            let c = plan.cursor_at(t);
            assert!((plan.mix_time(c) - t).abs() < 1e-6, "t={t}");
        }
    }

    #[test]
    fn sequential_plan_plays_tracks_back_to_back() {
        let sr = 22_050;
        let tracks = vec![plan_track(1, timing(120.0, 3.0, "8A")), plan_track(2, timing(90.0, 2.0, "1B"))];
        let plan = Arc::new(MixPlan::sequential(tracks));
        assert!((plan.total_duration() - 5.0).abs() < 1e-9);
        assert_eq!(plan.track_start_times(), vec![0.0, 3.0]);
        let mut provider =
            MemProvider(HashMap::from([(0usize, tone_track(220.0, sr, 3.0)), (1usize, tone_track(330.0, sr, 2.0))]));
        let mut r = MixRenderer::new(sr, plan, Cursor { segment: 0, local: 0.0 }, false);
        let mut buf = vec![0f32; r.chunk_frames() * 2];
        let mut frames = 0usize;
        let mut tracks_seen = std::collections::BTreeSet::new();
        while r.render(&mut provider, &mut buf) == RenderOutcome::Rendered {
            frames += r.chunk_frames();
            tracks_seen.insert(r.position().track);
        }
        assert_eq!(tracks_seen.into_iter().collect::<Vec<_>>(), vec![0, 1]);
        assert!(((frames as f64 / sr as f64) - 5.0).abs() < 0.05);
    }

    /// Energy profile at 10 values/s built from per-second (low, total) levels.
    fn profile(per_sec: &[(u8, u8)]) -> Arc<EnergyProfile> {
        let rate = 10.0;
        let mut low = Vec::new();
        let mut mid = Vec::new();
        for &(l, t) in per_sec {
            for _ in 0..10 {
                low.push(l);
                // total = (low + mid + high) / 3 with mid == high
                let m = ((3 * t as u32).saturating_sub(l as u32) / 2).min(255) as u8;
                mid.push(m);
            }
        }
        Arc::new(EnergyProfile::from_peaks(rate, &low, &mid, &mid))
    }

    #[test]
    fn swap_bar_follows_the_bass() {
        let full = [1.0; 8];
        // Incoming bass enters at bar 6.
        let in_low = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0];
        assert_eq!(choose_swap_bar(8, Some((&full, &in_low))), 6);
        // Outgoing bass drops out at bar 4, incoming has bass throughout.
        let out_low = [1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0];
        assert_eq!(choose_swap_bar(8, Some((&out_low, &full))), 4);
        // Nothing to go on: the middle, on a phrase line.
        assert_eq!(choose_swap_bar(8, Some((&full, &full))), 4);
        assert_eq!(choose_swap_bar(16, None), 8);
        assert_eq!(choose_swap_bar(2, Some((&full[..2], &full[..2]))), 1);
    }

    #[test]
    fn content_bounds_skip_silence_and_intro_cue_follows() {
        // 3 s silence, 54 s music, 3 s silence.
        let mut secs = vec![(0u8, 0u8); 3];
        secs.extend(std::iter::repeat_n((180u8, 150u8), 54));
        secs.extend(std::iter::repeat_n((0u8, 0u8), 3));
        let p = profile(&secs);
        let (a, b) = p.content_bounds(60.0);
        assert!((a - 3.0).abs() < 0.2 && (b - 57.0).abs() < 0.2, "{a} {b}");
        let t = timing(120.0, 60.0, "8A").with_profile(p);
        let k = default_in_start_beat(&t);
        assert!(t.beat_time(k) >= 3.0 - 0.25 * t.period, "first downbeat in the music");
        assert_eq!((k - t.downbeat_phase as i64) % 4, 0, "still a downbeat");
        let cue = default_out_cue_beat(&t, 4, 0.0);
        assert!(t.beat_time(cue) + 16.0 * t.period <= 57.0 + 1e-9, "overlap ends before the trailing silence");
    }

    /// A track whose energy is set per bar (bar `k` starts at beat `downbeat_phase + 4k`; the
    /// pickup before the first downbeat uses bar 0's level).
    fn barred(bpm: f64, bars: usize, level: impl Fn(usize) -> (u8, u8)) -> TrackTiming {
        let t = timing(bpm, 0.0, "8A");
        let duration = t.beat_time(t.downbeat_phase as i64 + 4 * bars as i64) + 0.05;
        let rate = 10.0;
        let (mut low, mut mid) = (Vec::new(), Vec::new());
        let bar0 = t.beat_time(t.downbeat_phase as i64);
        for i in 0..(duration * rate) as usize {
            let s = i as f64 / rate;
            let k = (((s - bar0) / (4.0 * t.period)).floor().max(0.0) as usize).min(bars - 1);
            let (l, tot) = level(k);
            low.push(l);
            mid.push(((3 * tot as u32).saturating_sub(l as u32) / 2).min(255) as u8);
        }
        let p = Arc::new(EnergyProfile::from_peaks(rate, &low, &mid, &mid));
        TrackTiming { duration, content_end: duration, play_end: duration, ..t }.with_profile(p)
    }

    const FULL: (u8, u8) = (200, 170);
    const STRIPPED: (u8, u8) = (30, 90);
    const QUIET: (u8, u8) = (40, 50);

    /// Two-bar pickup, then 8-bar phrases from bar `offset` alternating full / stripped, ending
    /// on a full phrase (no outro).
    fn phrased_track(bpm: f64, offset: usize, bars: usize) -> TrackTiming {
        barred(bpm, bars, |k| if k < offset || ((k - offset) / 8) % 2 == 1 { STRIPPED } else { FULL })
    }

    #[test]
    fn out_cue_sits_on_the_detected_phrase_grid() {
        // Phrases start at bar 3; 107 bars, the last phrase (99..107) is full.
        let t = phrased_track(120.0, 3, 107);
        let g = t.phrase_grid().expect("phrase grid");
        assert_eq!((g.length, g.offset), (8, 3));
        let cue = out_cue(&t, 4, 0.0);
        assert!(cue.phrase && !cue.outro, "{cue:?}");
        let bar = t.bar_of(cue.beat).unwrap();
        assert_eq!(bar % 8, 3, "on a phrase line, bar {bar}");
        // The latest phrase line that still fits the 4-bar overlap.
        assert_eq!(bar, 99);
        assert!(t.beat_time(cue.beat + 16) <= t.window().1);
        // Without a phrase grid the old 8-bar-from-first-downbeat rule applies.
        let plain = TrackTiming { phrases: None, ..t.clone() };
        let old = out_cue(&plain, 4, 0.0);
        assert!(!old.phrase);
        assert_eq!(plain.bar_of(old.beat).unwrap() % 8, 0);
    }

    #[test]
    fn out_cue_mixes_out_at_the_outro() {
        // Full music with breakdowns at bars 24 and 48, then a 16-bar quiet outro from bar 80.
        let t = barred(124.0, 96, |k| match k {
            24..=31 | 48..=55 => STRIPPED,
            80.. => QUIET,
            _ => FULL,
        });
        assert_eq!(t.phrase_grid().map(|g| (g.length, g.offset)), Some((8, 0)));
        let cue = out_cue(&t, 4, 0.0);
        assert!(cue.outro && cue.phrase, "{cue:?}");
        assert_eq!(t.bar_of(cue.beat), Some(80), "the outro start, not the end of the outro");
        // An overlap longer than the outro still has to fit, so 16 bars start earlier, on a line.
        let long = out_cue(&t, 16, 0.0);
        assert!(long.phrase);
        assert!(t.beat_time(long.beat + 64) <= t.window().1);
        // A trim that ends before the outro is respected.
        let trimmed = t.clone().with_trim(0.0, t.beat_time(t.downbeat_phase as i64 + 4 * 60));
        let tc = out_cue(&trimmed, 4, 0.0);
        assert!(!tc.outro);
        assert!(trimmed.beat_time(tc.beat + 16) <= trimmed.window().1 + 1e-9);
    }

    #[test]
    fn incoming_enters_on_its_first_phrase_line() {
        let out = phrased_track(124.0, 3, 107);
        // Two pickup bars before the first phrase.
        let inc = phrased_track(124.0, 2, 96);
        let start = in_start(&inc);
        assert!(start.phrase);
        assert_eq!(inc.bar_of(start.beat), Some(2), "pickup bars skipped");
        let spec = build_spec(TransitionPreset::Auto, &out, &inc, 4, 0);
        let g = TransitionGeometry::new(&out, &inc, &spec, 0.0);
        assert!(g.phrase_aligned(0));
        assert!((g.in_cue - inc.beat_time(start.beat)).abs() < 1e-12);
        // Slipping by a beat keeps the beat grid but breaks phrase alignment; a whole phrase
        // (32 beats) keeps it.
        for (slip, aligned) in [(1, false), (4, false), (32, true)] {
            let s = TransitionSpec { incoming_offset_beats: slip, ..spec.clone() };
            assert_eq!(TransitionGeometry::new(&out, &inc, &s, 0.0).phrase_aligned(slip), aligned, "slip {slip}");
        }
        // No phrase grid: first downbeat with music, not phrase-aligned.
        let flat = barred(124.0, 96, |_| FULL);
        assert!(flat.phrase_grid().is_none());
        assert_eq!(in_start(&flat).beat, flat.downbeat_phase as i64);
        let g = TransitionGeometry::new(&out, &flat, &build_spec(TransitionPreset::Auto, &out, &flat, 4, 0), 0.0);
        assert!(!g.phrase_aligned(0));
    }

    /// Attach a vocal envelope: bars where `sings(bar)` is true are fully sung.
    fn with_vocals(mut t: TrackTiming, sings: impl Fn(usize) -> bool) -> TrackTiming {
        let rate = 10.0;
        let bar0 = t.beat_time(t.downbeat_phase as i64);
        let values = (0..(t.duration * rate) as usize)
            .map(|i| {
                let s = i as f64 / rate;
                let bar = ((s - bar0) / (4.0 * t.period)).floor();
                if bar >= 0.0 && sings(bar as usize) { 230 } else { 10 }
            })
            .collect();
        t.vocals = Some(Arc::new(VocalEnvelope { rate, values }));
        t
    }

    #[test]
    fn vocals_steer_the_cue_points() {
        // Outgoing sings through its last three phrases (no outro); the incoming sings in its
        // first phrase (bars 2..10) but not the next one.
        let out = with_vocals(phrased_track(124.0, 0, 96), |b| b >= 72);
        let inc = with_vocals(phrased_track(124.0, 2, 96), |b| (2..10).contains(&b));
        let plain = (out_cue(&out, 4, 0.0), in_start(&inc));
        let (oc, ic, v) = choose_cues(&out, &inc, 4, 0.0, None);
        assert!(v.checked && v.avoided, "{v:?}");
        assert_eq!(v.clash_bars, 0);
        // Cheapest fix: the incoming enters one phrase later; the outgoing cue stays.
        assert_eq!(oc, plain.0);
        assert_eq!(inc.bar_of(ic.beat), Some(10));
        assert!(ic.phrase, "still on a phrase line");

        // No vocal data on one side: nothing to check, first choices stand.
        let silent = TrackTiming { vocals: None, ..inc.clone() };
        let (oc2, ic2, v2) = choose_cues(&out, &silent, 4, 0.0, None);
        assert!(!v2.checked);
        assert_eq!((oc2, ic2), plain);

        // Both sing everywhere: unavoidable, so Auto tightens the blend around the swap.
        let out_all = with_vocals(phrased_track(124.0, 0, 96), |_| true);
        let inc_all = with_vocals(phrased_track(124.0, 2, 96), |_| true);
        let g = TransitionGeometry::new(&out_all, &inc_all, &build_spec(TransitionPreset::Auto, &out_all, &inc_all, 8, 0), 0.0);
        assert_eq!(g.vocal.clash_bars, 8);
        let (o, i) = auto_curves(&out_all, &inc_all, 8, 0);
        let swap = i.eq.iter().find(|n| n.y >= 1.0).map(|n| n.x).unwrap();
        assert_eq!(deck_params(&i, swap - 0.2).volume, 0.0, "incoming waits until a bar before the swap");
        assert_eq!(deck_params(&o, swap + 0.2).volume, 0.0, "outgoing gone a bar after it");
    }

    #[test]
    fn a_hand_placed_out_cue_is_used_and_clamped() {
        let out = phrased_track(120.0, 3, 107);
        let inc = phrased_track(120.0, 2, 96);
        let auto = out_cue(&out, 4, 0.0);
        let mine = out.downbeat_phase as i64 + 4 * 59; // bar 59: a phrase line (59 = 3 + 7*8)
        let spec = build_spec_at(TransitionPreset::Auto, &out, &inc, 4, 0, Some(mine));
        assert_eq!(spec.out_cue_beat, Some(mine));
        let g = TransitionGeometry::new(&out, &inc, &spec, 0.0);
        assert_eq!(g.out_cue_beat, mine);
        assert_eq!(g.auto_out_cue_beat, auto.beat);
        assert!(g.phrase_cues);
        // Out of range: clamped so the overlap still fits.
        let (lo, hi) = out_cue_range(&out, 4, 0.0);
        for (wanted, expect) in [(100_000, hi), (-50, lo)] {
            let s = TransitionSpec { out_cue_beat: Some(wanted), ..spec.clone() };
            assert_eq!(TransitionGeometry::new(&out, &inc, &s, 0.0).out_cue_beat, expect);
        }
        // The playlist plan follows the hand-placed cue too.
        let plan = MixPlan::playlist(vec![plan_track(1, out.clone()), plan_track(2, inc.clone())], vec![spec]);
        assert_eq!(plan.transitions[0].geo.out_cue_beat, mine);
    }

    #[test]
    fn auto_adapts_to_energy_and_keys() {
        // Outgoing: dense throughout. Incoming: drums-only intro (low total, no bass) for 40 s.
        let out = timing(124.0, 240.0, "8A").with_profile(profile(&vec![(200, 170); 240]));
        let mut inc_secs = vec![(10u8, 60u8); 40];
        inc_secs.extend(std::iter::repeat_n((200u8, 170u8), 200));
        let inc = timing(124.0, 240.0, "8A").with_profile(profile(&inc_secs));
        let (o, i) = auto_curves(&out, &inc, 8, 0);
        let swap = i.eq.iter().find(|n| n.y >= 1.0).map(|n| n.x).unwrap();
        // Sparse intro: incoming is at full level well before the swap.
        let full_at = i.volume.iter().find(|n| n.y >= 1.0).map(|n| n.x).unwrap();
        assert!(full_at <= swap * 0.5 + 1e-9, "full at {full_at}, swap {swap}");
        assert_eq!(deck_params(&o, 0.0).volume, 1.0);
        assert_eq!(deck_params(&o, 1.0).volume, 0.0);
        assert_eq!(deck_params(&i, 0.0).eq, 0.0, "incoming bass is cut before the swap");

        // Key clash: incoming held back and low-passed until the swap, hard bass step.
        let clash_in = timing(124.0, 240.0, "2B").with_profile(profile(&vec![(200, 170); 240]));
        let (o2, i2) = auto_curves(&out, &clash_in, 8, 0);
        assert!(o2.eq[0].step, "hard 90-degree bass swap on a clash");
        assert!(deck_params(&i2, 0.0).fx < 0.4, "incoming low-passed at the start");
        assert_eq!(deck_params(&i2, 0.1).volume, 0.0, "incoming silent early on a clash");
        assert!(deck_params(&o2, 1.0).fx > 0.6, "outgoing thinned out with a deeper high-pass");

        // Without energy data Auto still produces a sane centred swap.
        let (o3, _) = auto_curves(&timing(124.0, 240.0, "8A"), &timing(126.0, 240.0, "8A"), 8, 0);
        assert_eq!(deck_params(&o3, 0.4).eq, 1.0);
        assert_eq!(deck_params(&o3, 0.6).eq, 0.0);
    }

    #[test]
    fn default_bars_is_four_and_fits_short_tracks() {
        let a = timing(124.0, 300.0, "8A");
        assert_eq!(default_bars(&a, &timing(125.0, 300.0, "8A")), 4);
        assert_eq!(default_bars(&a, &timing(124.0, 300.0, "2B")), 4);
        assert_eq!(default_bars(&a, &timing(131.0, 300.0, "10A")), 4);
        assert_eq!(default_spec(&a, &timing(125.0, 300.0, "8A")).bars, 4);
        // 4 bars at 124 bpm is ~7.7 s; a 15 s track only has room for 2.
        assert_eq!(default_bars(&a, &timing(125.0, 15.0, "8A")), 2);
    }

    #[test]
    fn trims_bound_the_mix() {
        let a = timing(120.0, 60.0, "8A").with_trim(10.0, 40.0);
        let b = timing(120.0, 60.0, "8A").with_trim(20.0, 50.0);
        let spec = build_spec(TransitionPreset::Fade, &a, &b, 4, 0);
        let plan = MixPlan::playlist(vec![plan_track(1, a.clone()), plan_track(2, b.clone())], vec![spec]);
        let Segment::Solo { start, .. } = plan.segments[0] else { panic!() };
        assert_eq!(start, 10.0, "first track starts at its trim");
        let geo = &plan.transitions[0].geo;
        assert!(geo.out_src(geo.beats) <= 40.0 + 1e-9, "overlap finishes inside the outgoing trim");
        assert!(geo.in_cue >= 20.0 - 0.25 * b.period, "incoming enters inside its trim");
        let Segment::Solo { end, .. } = *plan.segments.last().unwrap() else { panic!() };
        assert_eq!(end, 50.0, "last track stops at its trim end");
        // Untouched by tiny or inverted trims.
        let c = timing(120.0, 60.0, "8A").with_trim(30.0, 30.2);
        assert_eq!((c.play_start, c.play_end), (0.0, 60.0));
        // Sequential plans honour trims too.
        let seq = MixPlan::sequential(vec![plan_track(1, a), plan_track(2, b)]);
        assert!((seq.total_duration() - 60.0).abs() < 1e-9);
    }

    #[test]
    fn gate_silences_outside_the_window() {
        let mut l = vec![1.0f32; 1000];
        let mut r = vec![1.0f32; 1000];
        // Source runs 0.99 s .. 1.09 s at 0.1 ms per sample; window starts at 1.0 s.
        gate(&mut l, &mut r, 0.99, 0.0001, 1.0, 5.0);
        assert_eq!(l[0], 0.0);
        assert!(l[150] > 0.0 && l[150] < 1.0, "fading in");
        assert_eq!(l[999], 1.0);
    }

    struct MemProvider(HashMap<usize, Arc<DecodedAudio>>);
    impl TrackProvider for MemProvider {
        fn audio(&mut self, index: usize) -> Option<Arc<DecodedAudio>> {
            self.0.get(&index).cloned()
        }
        fn want(&mut self, _: &[usize]) {}
    }

    pub fn tone_track(freq: f32, sr: u32, secs: f64) -> Arc<DecodedAudio> {
        let n = (sr as f64 * secs) as usize;
        let mut samples = Vec::with_capacity(2 * n);
        for i in 0..n {
            let v = 0.3 * (2.0 * std::f32::consts::PI * freq * i as f32 / sr as f32).sin();
            samples.push(v);
            samples.push(v);
        }
        Arc::new(DecodedAudio { sample_rate: sr, channels: 2, samples, codec: "PCM".into(), source_rate: sr })
    }

    #[test]
    fn renderer_plays_whole_playlist_through_transitions() {
        let sr = 22_050;
        let tracks = vec![plan_track(1, timing(120.0, 40.0, "8A")), plan_track(2, timing(126.0, 40.0, "8A"))];
        let spec = build_spec(TransitionPreset::Fade, &tracks[0].timing, &tracks[1].timing, 4, 0);
        let plan = Arc::new(MixPlan::playlist(tracks, vec![spec]));
        let mut provider =
            MemProvider(HashMap::from([(0usize, tone_track(220.0, sr, 40.0)), (1usize, tone_track(330.0, sr, 40.0))]));
        let mut r = MixRenderer::new(sr, plan.clone(), Cursor { segment: 0, local: 0.0 }, false);
        let mut buf = vec![0f32; r.chunk_frames() * 2];
        let mut frames = 0usize;
        let mut saw_overlap = false;
        let mut peak = 0f32;
        loop {
            match r.render(&mut provider, &mut buf) {
                RenderOutcome::Rendered => {
                    frames += r.chunk_frames();
                    peak = buf.iter().fold(peak, |m, v| m.max(v.abs()));
                    saw_overlap |= r.position().transition.is_some();
                }
                RenderOutcome::Finished => break,
                RenderOutcome::Buffering => panic!("all audio is in memory"),
            }
            assert!(frames < sr as usize * 200, "runaway render");
        }
        assert!(saw_overlap);
        let rendered = frames as f64 / sr as f64;
        assert!((rendered - plan.total_duration()).abs() < 0.1, "{rendered} vs {}", plan.total_duration());
        assert!(peak <= 1.0 && peak > 0.2);
    }

    #[test]
    fn audition_loops_and_hot_swaps() {
        let sr = 22_050;
        let a = plan_track(1, timing(120.0, 60.0, "8A"));
        let b = plan_track(2, timing(122.0, 60.0, "8A"));
        let spec = build_spec(TransitionPreset::Auto, &a.timing, &b.timing, 2, 0);
        let plan = Arc::new(MixPlan::audition(a.clone(), b.clone(), spec.clone()));
        let mut provider =
            MemProvider(HashMap::from([(0usize, tone_track(220.0, sr, 60.0)), (1usize, tone_track(330.0, sr, 60.0))]));
        let mut r = MixRenderer::new(sr, plan, Cursor { segment: 0, local: 0.0 }, true);
        let mut buf = vec![0f32; r.chunk_frames() * 2];
        let mut wrapped = false;
        let mut last = 0.0;
        for _ in 0..2000 {
            assert_eq!(r.render(&mut provider, &mut buf), RenderOutcome::Rendered);
            let p = r.position().overlap_progress;
            if p < last {
                wrapped = true;
            }
            last = p;
        }
        assert!(wrapped, "audition must loop");
        let mut edited = spec;
        edited.incoming_offset_beats = 4;
        edited.preset = TransitionPreset::Custom;
        let before = r.position().overlap_progress;
        r.set_plan(Arc::new(MixPlan::audition(a, b, edited)));
        assert!((r.position().overlap_progress - before).abs() < 1e-9);
        assert_eq!(r.render(&mut provider, &mut buf), RenderOutcome::Rendered);
    }
}
