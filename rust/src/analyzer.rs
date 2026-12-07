//! Track analysis: tempo + beat/downbeat grid, Camelot key, 3-band waveform peaks, loudness and
//! where vocals (or other lead lines) play.
//!
//! All spectral work uses `rustfft` on Hann-windowed frames of the mono signal at 44.1 kHz.

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

/// Analysis sample rate. Peaks use a hop of 294 samples => exactly 150 peaks per second.
pub const ANALYSIS_RATE: u32 = 44_100;
pub const PEAKS_PER_SECOND: f64 = 150.0;
pub const MIN_BPM: f64 = 70.0;
pub const MAX_BPM: f64 = 175.0;

const FRAME: usize = 2048;
/// Offset of spectral-flux onset peaks relative to the true attack. With frame-centred STFT and
/// log compression the flux peaks while the attack is still entering the window, i.e. early.
/// Calibrated with the synthetic drum-loop test below (consistent -13.7 ms across tempos).
const ONSET_LATENCY_SECS: f64 = -0.0137;
/// Kick-band flux must carry at least this share of broadband flux to lead the beat envelope.
const LOW_BAND_MIN_SHARE: f64 = 0.02;
/// Weight of (normalised) broadband flux added to the kick-band envelope.
const BROADBAND_WEIGHT: f32 = 0.3;

#[derive(Debug, Clone, Default)]
pub struct WaveformPeaks {
    /// Peaks per second.
    pub rate: f64,
    pub low: Vec<u8>,
    pub mid: Vec<u8>,
    pub high: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct KeyEstimate {
    /// Pitch class of the tonic, C = 0.
    pub tonic: u8,
    pub minor: bool,
    pub camelot: String,
    pub name: String,
    pub confidence: f32,
}

#[derive(Debug, Clone)]
pub struct BeatGrid {
    pub bpm: f64,
    /// Seconds per beat.
    pub period: f64,
    /// Time of the first grid beat at or after 0 s.
    pub first_beat: f64,
    pub beats: Vec<f64>,
    pub downbeats: Vec<f64>,
    /// Index (0..4) of the first downbeat within `beats`.
    pub downbeat_phase: usize,
    pub confidence: f32,
}

#[derive(Debug, Clone)]
pub struct AnalysisResult {
    pub duration_secs: f64,
    pub grid: BeatGrid,
    pub key: KeyEstimate,
    pub peaks: WaveformPeaks,
    /// Gated RMS loudness in dBFS.
    pub loudness_db: f64,
    pub vocal: VocalEnvelope,
}

/// How strongly a vocal or lead melody plays over time, 0 (none) ..= 255 (clearly).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VocalEnvelope {
    /// Values per second.
    pub rate: f64,
    pub values: Vec<u8>,
}

/// Analyse a mono signal.
pub fn analyze(samples: &[f32], rate: u32) -> AnalysisResult {
    let duration_secs = samples.len() as f64 / rate as f64;
    let spec = spectral_pass(samples, rate);
    let grid = estimate_grid(&spec, duration_secs);
    let key = estimate_key(samples, rate);
    let peaks = WaveformPeaks {
        rate: spec.env_rate,
        low: quantize_band(&spec.low, &[&spec.low, &spec.mid, &spec.high], 1.0, 1.0),
        mid: quantize_band(&spec.mid, &[&spec.low, &spec.mid, &spec.high], 0.15, 0.86),
        high: quantize_band(&spec.high, &[&spec.low, &spec.mid, &spec.high], 0.08, 0.66),
    };
    AnalysisResult { duration_secs, grid, key, peaks, loudness_db: loudness_db(samples, rate), vocal: vocal_envelope(samples, rate) }
}

// ------------------------------------------------------------------------------------------------
// STFT pass: onset envelopes and band energies
// ------------------------------------------------------------------------------------------------

pub(crate) struct SpectralPass {
    pub env_rate: f64,
    pub flux: Vec<f32>,
    pub low_flux: Vec<f32>,
    pub low: Vec<f32>,
    pub mid: Vec<f32>,
    pub high: Vec<f32>,
}

fn hann(n: usize) -> Vec<f32> {
    (0..n).map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos()).collect()
}

fn band_bins(rate: u32, n: usize, lo: f64, hi: f64) -> (usize, usize) {
    let df = rate as f64 / n as f64;
    let a = ((lo / df).ceil() as usize).max(1);
    let b = ((hi / df).floor() as usize).min(n / 2);
    (a, b.max(a))
}

pub(crate) fn spectral_pass(x: &[f32], rate: u32) -> SpectralPass {
    let hop = ((rate as f64 / PEAKS_PER_SECOND).round() as usize).max(1);
    let env_rate = rate as f64 / hop as f64;
    let frames = x.len() / hop + 1;
    let window = hann(FRAME);
    let win_sum: f32 = window.iter().sum();
    let norm = 2.0 / win_sum;
    let fft: Arc<dyn Fft<f32>> = FftPlanner::new().plan_fft_forward(FRAME);
    let mut buf = vec![Complex32::new(0.0, 0.0); FRAME];
    let mut scratch = vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()];

    let (l0, l1) = band_bins(rate, FRAME, 20.0, 250.0);
    let (m0, m1) = band_bins(rate, FRAME, 250.0, 4000.0);
    let (h0, h1) = band_bins(rate, FRAME, 4000.0, 20_000.0);
    let (_, flux_hi) = band_bins(rate, FRAME, 0.0, 11_000.0);
    let (_, kick_hi) = band_bins(rate, FRAME, 0.0, 130.0);

    let mut prev_log = vec![0f32; flux_hi + 1];
    let mut cur_log = vec![0f32; flux_hi + 1];
    let mut out = SpectralPass {
        env_rate,
        flux: Vec::with_capacity(frames),
        low_flux: Vec::with_capacity(frames),
        low: Vec::with_capacity(frames),
        mid: Vec::with_capacity(frames),
        high: Vec::with_capacity(frames),
    };
    let half = (FRAME / 2) as i64;
    for t in 0..frames {
        let start = (t * hop) as i64 - half;
        for (i, slot) in buf.iter_mut().enumerate() {
            let idx = start + i as i64;
            let v = if idx >= 0 && (idx as usize) < x.len() { x[idx as usize] } else { 0.0 };
            *slot = Complex32::new(v * window[i], 0.0);
        }
        fft.process_with_scratch(&mut buf, &mut scratch);

        let band = |a: usize, b: usize| -> f32 {
            let mut e = 0.0f32;
            for c in &buf[a..=b] {
                e += c.norm_sqr();
            }
            e.sqrt() * norm
        };
        out.low.push(band(l0, l1));
        out.mid.push(band(m0, m1));
        out.high.push(band(h0, h1));

        let mut flux = 0.0f32;
        let mut kick = 0.0f32;
        for k in 1..=flux_hi {
            let lm = (1.0 + 1000.0 * buf[k].norm() * norm).ln();
            cur_log[k] = lm;
            let d = lm - prev_log[k];
            if d > 0.0 {
                flux += d;
                if k <= kick_hi {
                    kick += d;
                }
            }
        }
        std::mem::swap(&mut prev_log, &mut cur_log);
        out.flux.push(if t == 0 { 0.0 } else { flux });
        out.low_flux.push(if t == 0 { 0.0 } else { kick });
    }
    out
}

fn percentile(v: &[f32], q: f64) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s: Vec<f32> = v.to_vec();
    let idx = ((s.len() - 1) as f64 * q).round() as usize;
    let (_, nth, _) = s.select_nth_unstable_by(idx, |a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    *nth
}

/// Map band amplitudes to 0..255 with a perceptual curve. `floor_ratio` keeps near-silent bands
/// from being blown up to full scale.
fn quantize_band(band: &[f32], all: &[&Vec<f32>], floor_ratio: f32, scale: f32) -> Vec<u8> {
    let global = all.iter().map(|b| percentile(b, 0.995)).fold(0f32, f32::max);
    let reference = percentile(band, 0.995).max(global * floor_ratio);
    if reference <= 1e-9 {
        return vec![0; band.len()];
    }
    band.iter()
        .map(|&v| ((v / reference).min(1.0).powf(0.75) * scale * 255.0).round().clamp(0.0, 255.0) as u8)
        .collect()
}

/// Gated block RMS (400 ms blocks, blocks below -70 dBFS ignored) in dBFS.
pub fn loudness_db(x: &[f32], rate: u32) -> f64 {
    let block = (rate as usize * 4 / 10).max(1);
    let mut energies = Vec::new();
    for chunk in x.chunks(block) {
        let e = chunk.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>() / chunk.len() as f64;
        if e > 1e-7 {
            energies.push(e);
        }
    }
    if energies.is_empty() {
        return -70.0;
    }
    let mean = energies.iter().sum::<f64>() / energies.len() as f64;
    // Relative gate like EBU R128: drop blocks 10 dB below the ungated mean.
    let gated: Vec<f64> = energies.iter().copied().filter(|&e| e > mean * 0.1).collect();
    let m = gated.iter().sum::<f64>() / gated.len().max(1) as f64;
    10.0 * m.max(1e-12).log10()
}

// ------------------------------------------------------------------------------------------------
// Tempo and beat grid
// ------------------------------------------------------------------------------------------------

fn interp(v: &[f32], pos: f64) -> f32 {
    if pos < 0.0 {
        return 0.0;
    }
    let i = pos.floor() as usize;
    if i + 1 >= v.len() {
        return v.get(i).copied().unwrap_or(0.0);
    }
    let f = (pos - i as f64) as f32;
    v[i] + (v[i + 1] - v[i]) * f
}

/// Remove the slowly varying part of an onset envelope and half-wave rectify; then normalise to
/// unit standard deviation.
fn prepare_envelope(env: &[f32], env_rate: f64) -> Vec<f32> {
    let n = env.len();
    if n == 0 {
        return Vec::new();
    }
    let w = (0.2 * env_rate).round() as usize;
    let mut prefix = vec![0f64; n + 1];
    for i in 0..n {
        prefix[i + 1] = prefix[i] + env[i] as f64;
    }
    let mut out: Vec<f32> = (0..n)
        .map(|i| {
            let a = i.saturating_sub(w);
            let b = (i + w + 1).min(n);
            let mean = (prefix[b] - prefix[a]) / (b - a) as f64;
            (env[i] as f64 - mean).max(0.0) as f32
        })
        .collect();
    // Light smoothing so interpolated sampling is robust.
    let copy = out.clone();
    for i in 1..n.saturating_sub(1) {
        out[i] = 0.25 * copy[i - 1] + 0.5 * copy[i] + 0.25 * copy[i + 1];
    }
    let mean = out.iter().map(|&v| v as f64).sum::<f64>() / n as f64;
    let var = out.iter().map(|&v| (v as f64 - mean).powi(2)).sum::<f64>() / n as f64;
    let sd = var.sqrt().max(1e-9) as f32;
    out.iter_mut().for_each(|v| *v /= sd);
    out
}

fn autocorrelation(env: &[f32], max_lag: usize) -> Vec<f32> {
    let n = env.len();
    let mean = env.iter().map(|&v| v as f64).sum::<f64>() / n.max(1) as f64;
    let size = (2 * n).next_power_of_two();
    let mut planner = FftPlanner::<f32>::new();
    let fwd = planner.plan_fft_forward(size);
    let inv = planner.plan_fft_inverse(size);
    let mut buf: Vec<Complex32> = (0..size)
        .map(|i| Complex32::new(if i < n { env[i] - mean as f32 } else { 0.0 }, 0.0))
        .collect();
    fwd.process(&mut buf);
    for c in buf.iter_mut() {
        *c = Complex32::new(c.norm_sqr(), 0.0);
    }
    inv.process(&mut buf);
    let max_lag = max_lag.min(n.saturating_sub(1));
    (0..=max_lag)
        .map(|l| buf[l].re / size as f32 / (n - l).max(1) as f32)
        .collect()
}

fn tempo_salience(acf: &[f32], env_rate: f64, bpm: f64) -> f64 {
    let lag = 60.0 * env_rate / bpm;
    let mut s = 0.0;
    for k in 1..=4 {
        s += interp(acf, lag * k as f64) as f64 / (k as f64).sqrt();
    }
    s
}

/// Mean onset strength sampled on a grid of `period` frames starting at `phase`.
fn grid_strength(env: &[f32], period: f64, phase: f64) -> f64 {
    if period <= 0.0 {
        return 0.0;
    }
    let mut sum = 0.0;
    let mut count = 0usize;
    let mut pos = phase;
    while pos < env.len() as f64 {
        if pos >= 0.0 {
            sum += interp(env, pos) as f64;
            count += 1;
        }
        pos += period;
    }
    if count == 0 { 0.0 } else { sum / count as f64 }
}

fn best_phase(env: &[f32], period: f64) -> (f64, f64) {
    let mut best = (0.0, f64::MIN);
    let mut ph = 0.0;
    while ph < period {
        let s = grid_strength(env, period, ph);
        if s > best.1 {
            best = (ph, s);
        }
        ph += 0.25;
    }
    best
}

/// Global tempo in BPM from the onset autocorrelation, resolved into [70, 175].
fn estimate_tempo(env: &[f32], env_rate: f64) -> f64 {
    let max_lag = (4.0 * 60.0 * env_rate / MIN_BPM).ceil() as usize + 4;
    let acf = autocorrelation(env, max_lag);
    let mut cands: Vec<(f64, f64)> = Vec::new();
    let mut bpm = MIN_BPM;
    while bpm <= MAX_BPM + 1e-9 {
        cands.push((bpm, tempo_salience(&acf, env_rate, bpm)));
        bpm += 0.05;
    }
    let min_s = cands.iter().map(|c| c.1).fold(f64::MAX, f64::min);
    let mut best = (120.0, f64::MIN);
    for &(b, s) in &cands {
        let prior = (-0.5 * ((b / 122.0).log2() / 0.9).powi(2)).exp();
        let w = (s - min_s) * prior;
        if w > best.1 {
            best = (b, w);
        }
    }
    // Fine refinement without prior.
    let mut refined = best.0;
    let mut best_s = f64::MIN;
    let mut b = best.0 - 0.5;
    while b <= best.0 + 0.5 {
        let s = tempo_salience(&acf, env_rate, b);
        if s > best_s {
            best_s = s;
            refined = b;
        }
        b += 0.005;
    }
    // Half-time check: if off-beats are nearly as strong as beats, the true tempo is double.
    if refined * 2.0 <= MAX_BPM {
        let period = 60.0 * env_rate / refined;
        let (ph, on) = best_phase(env, period);
        let off = grid_strength(env, period, ph + period / 2.0);
        if on > 0.0 && off > 0.75 * on {
            refined *= 2.0;
        }
    }
    refined.clamp(MIN_BPM, MAX_BPM)
}

/// Dynamic-programming beat tracker (Ellis 2007); returns beat positions in frames.
fn track_beats(env: &[f32], period: f64) -> Vec<f64> {
    let n = env.len();
    if n == 0 || period < 2.0 {
        return Vec::new();
    }
    let alpha = 100.0f64;
    let lo = (period / 2.0).round() as usize;
    let hi = (2.0 * period).round() as usize;
    let mut score = vec![0f64; n];
    let mut back = vec![usize::MAX; n];
    for t in 0..n {
        let mut best = f64::MIN;
        let mut arg = usize::MAX;
        if t >= lo {
            let start = t.saturating_sub(hi);
            for (tau, &prev) in score.iter().enumerate().take(t - lo + 1).skip(start) {
                let d = ((t - tau) as f64 / period).ln();
                let s = prev - alpha * d * d;
                if s > best {
                    best = s;
                    arg = tau;
                }
            }
        }
        score[t] = env[t] as f64 + if arg == usize::MAX { 0.0 } else { best.max(0.0) };
        back[t] = if arg != usize::MAX && best > 0.0 { arg } else { usize::MAX };
    }
    let tail_start = n.saturating_sub(period.ceil() as usize);
    let mut t = (tail_start..n).max_by(|&a, &b| score[a].partial_cmp(&score[b]).unwrap()).unwrap_or(n - 1);
    let mut beats = vec![t as f64];
    while back[t] != usize::MAX {
        t = back[t];
        beats.push(t as f64);
    }
    beats.reverse();
    beats
}

/// Robust linear fit `beat = a + period * index` with beat indices assigned by rounding.
fn fit_grid(beats: &[f64], period: f64) -> Option<(f64, f64)> {
    if beats.len() < 4 {
        return None;
    }
    let b0 = beats[0];
    let mut pts: Vec<(f64, f64)> = beats.iter().map(|&b| (((b - b0) / period).round(), b)).collect();
    let mut fit = None;
    for _ in 0..3 {
        if pts.len() < 4 {
            break;
        }
        let n = pts.len() as f64;
        let sx: f64 = pts.iter().map(|p| p.0).sum();
        let sy: f64 = pts.iter().map(|p| p.1).sum();
        let sxx: f64 = pts.iter().map(|p| p.0 * p.0).sum();
        let sxy: f64 = pts.iter().map(|p| p.0 * p.1).sum();
        let den = n * sxx - sx * sx;
        if den.abs() < 1e-9 {
            break;
        }
        let slope = (n * sxy - sx * sy) / den;
        let icpt = (sy - slope * sx) / n;
        fit = Some((icpt, slope));
        pts.retain(|p| (p.1 - (icpt + slope * p.0)).abs() < period * 0.15);
    }
    fit
}

fn estimate_grid(spec: &SpectralPass, duration: f64) -> BeatGrid {
    let env_rate = spec.env_rate;
    // Broadband flux is dominated by hi-hats and other noisy off-beat material (hundreds of bins
    // versus a handful for the kick), so when the track has real kick-band activity the beat
    // envelope is led by sub-130 Hz onsets, with broadband flux as a secondary cue.
    let full = prepare_envelope(&spec.flux, env_rate);
    let low = prepare_envelope(&spec.low_flux, env_rate);
    let mean = |v: &[f32]| v.iter().map(|&x| x as f64).sum::<f64>() / v.len().max(1) as f64;
    let use_low = mean(&spec.low_flux) > LOW_BAND_MIN_SHARE * mean(&spec.flux);
    let env: Vec<f32> = if use_low { low.iter().zip(&full).map(|(&l, &f)| l + BROADBAND_WEIGHT * f).collect() } else { full };
    if env.len() < (env_rate * 4.0) as usize {
        return fallback_grid(duration);
    }
    let bpm0 = estimate_tempo(&env, env_rate);
    let p0 = 60.0 * env_rate / bpm0;
    let dp = track_beats(&env, p0);
    let (mut icpt, mut period) = fit_grid(&dp, p0).unwrap_or_else(|| (best_phase(&env, p0).0, p0));
    if !(period.is_finite()) || period <= 0.0 || (period / p0 - 1.0).abs() > 0.05 {
        period = p0;
        icpt = best_phase(&env, p0).0;
    }

    // Joint refinement of period and phase against the onset envelope.
    let mut best = (period, icpt, f64::MIN);
    for i in -30..=30 {
        let p = period * (1.0 + i as f64 * 0.0001);
        for j in -16..=16 {
            let ph = icpt + j as f64 * 0.25;
            let s = grid_strength(&env, p, ph.rem_euclid(p));
            if s > best.2 {
                best = (p, ph, s);
            }
        }
    }
    period = best.0;
    icpt = best.1;

    // Snap to an integer BPM when that loses (almost) no alignment.
    let bpm_raw = 60.0 * env_rate / period;
    let rounded = bpm_raw.round();
    if (bpm_raw - rounded).abs() < 0.06 {
        let p_int = 60.0 * env_rate / rounded;
        let mut best_int = (icpt, f64::MIN);
        for j in -16..=16 {
            let ph = icpt + j as f64 * 0.25;
            let s = grid_strength(&env, p_int, ph.rem_euclid(p_int));
            if s > best_int.1 {
                best_int = (ph, s);
            }
        }
        if best_int.1 >= best.2 * 0.985 {
            period = p_int;
            icpt = best_int.0;
        }
    }

    let confidence = {
        let on = grid_strength(&env, period, icpt.rem_euclid(period));
        let off = grid_strength(&env, period, (icpt + period / 2.0).rem_euclid(period));
        ((on - off) / on.max(1e-9)).clamp(0.0, 1.0) as f32
    };

    let period_s = period / env_rate;
    let anchor = icpt / env_rate - ONSET_LATENCY_SECS;
    let first_beat = anchor - (anchor / period_s).floor() * period_s;
    let mut beats = Vec::new();
    let mut t = first_beat;
    while t < duration {
        beats.push(t);
        t += period_s;
    }

    // Downbeat phase: strongest combined kick + full-band onset on every 4th beat.
    let mut phase_scores = [0f64; 4];
    let mut counts = [0usize; 4];
    for (i, &b) in beats.iter().enumerate() {
        let f = (b + ONSET_LATENCY_SECS) * env_rate;
        phase_scores[i % 4] += interp(&low, f) as f64 + 0.5 * interp(&env, f) as f64;
        counts[i % 4] += 1;
    }
    let mut downbeat_phase = 0;
    for q in 0..4 {
        let a = phase_scores[q] / counts[q].max(1) as f64;
        let b = phase_scores[downbeat_phase] / counts[downbeat_phase].max(1) as f64;
        if a > b {
            downbeat_phase = q;
        }
    }
    let downbeats = beats.iter().skip(downbeat_phase).step_by(4).copied().collect();
    BeatGrid {
        bpm: 60.0 / period_s,
        period: period_s,
        first_beat,
        beats,
        downbeats,
        downbeat_phase,
        confidence,
    }
}

fn fallback_grid(duration: f64) -> BeatGrid {
    let period = 0.5;
    let beats: Vec<f64> = (0..).map(|i| i as f64 * period).take_while(|&t| t < duration).collect();
    let downbeats = beats.iter().step_by(4).copied().collect();
    BeatGrid { bpm: 120.0, period, first_beat: 0.0, beats, downbeats, downbeat_phase: 0, confidence: 0.0 }
}

// ------------------------------------------------------------------------------------------------
// Vocal / lead presence
// ------------------------------------------------------------------------------------------------

/// Values per second in a [`VocalEnvelope`].
pub const VOCAL_RATE: f64 = 10.0;
const VOCAL_FPS: f64 = 50.0;
const VOCAL_BANDS: usize = 36;
const VOCAL_LO_HZ: f64 = 200.0;
const VOCAL_HI_HZ: f64 = 4000.0;
/// Score that maps to full scale; calibrated on the synthetic singer test below.
const VOCAL_FULL_SCALE: f32 = 0.22;

/// Where a voice or other lead melody plays, without any trained model.
///
/// A sung line is harmonic (its energy sits on a few frequencies, unlike a snare or hi-hat) and
/// keeps moving: notes, syllables and vibrato change the spectrum several times a second. Pads
/// and chords are harmonic but hold still for bars at a time; drums are short and noisy. So, on
/// 36 log-spaced bands between 200 Hz and 4 kHz:
///
/// 1. a 140 ms median per band removes drum hits,
/// 2. the spectral change between frames 40 ms apart, averaged over half a second, measures
///    movement (a chord change is a single blip),
/// 3. only peaks standing above each frame's noise floor count (harmonics, not noise), weighted
///    by how much of that tonal content there is.
pub fn vocal_envelope(x: &[f32], rate: u32) -> VocalEnvelope {
    let hop = ((rate as f64 / VOCAL_FPS).round() as usize).max(1);
    let frames = x.len() / hop + 1;
    let window = hann(FRAME);
    let fft: Arc<dyn Fft<f32>> = FftPlanner::new().plan_fft_forward(FRAME);
    let mut buf = vec![Complex32::new(0.0, 0.0); FRAME];
    let mut scratch = vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()];
    // Bin → band (log-spaced; bands narrower than a bin share it).
    let df = rate as f64 / FRAME as f64;
    let ratio = (VOCAL_HI_HZ / VOCAL_LO_HZ).ln();
    let mut bin_band = Vec::new();
    for k in 1..FRAME / 2 {
        let f = k as f64 * df;
        if (VOCAL_LO_HZ..VOCAL_HI_HZ).contains(&f) {
            let b = (((f / VOCAL_LO_HZ).ln() / ratio) * VOCAL_BANDS as f64) as usize;
            bin_band.push((k, b.min(VOCAL_BANDS - 1)));
        }
    }
    let mut bins_in = [0f32; VOCAL_BANDS];
    for &(_, b) in &bin_band {
        bins_in[b] += 1.0;
    }
    let used: Vec<usize> = (0..VOCAL_BANDS).filter(|&b| bins_in[b] > 0.0).collect();
    let mut raw = vec![[0f32; VOCAL_BANDS]; frames];
    let half = (FRAME / 2) as i64;
    for (t, row) in raw.iter_mut().enumerate() {
        let start = (t * hop) as i64 - half;
        for (i, slot) in buf.iter_mut().enumerate() {
            let idx = start + i as i64;
            let v = if idx >= 0 && (idx as usize) < x.len() { x[idx as usize] } else { 0.0 };
            *slot = Complex32::new(v * window[i], 0.0);
        }
        fft.process_with_scratch(&mut buf, &mut scratch);
        for &(k, b) in &bin_band {
            row[b] += buf[k].norm_sqr();
        }
        // Mean power per bin, so broadband noise is flat across the log-spaced bands.
        for b in 0..VOCAL_BANDS {
            row[b] = if bins_in[b] > 0.0 { (row[b] / bins_in[b]).sqrt() } else { 0.0 };
        }
    }
    // 1. Median over 9 frames (180 ms) per band.
    let med = 4usize;
    let mut h = vec![[0f32; VOCAL_BANDS]; frames];
    let mut win = Vec::with_capacity(2 * med + 1);
    for (t, row) in h.iter_mut().enumerate() {
        for (b, out) in row.iter_mut().enumerate() {
            win.clear();
            win.extend((t.saturating_sub(med)..(t + med + 1).min(frames)).map(|u| raw[u][b]));
            let m = win.len() / 2;
            win.select_nth_unstable_by(m, |a, c| a.partial_cmp(c).unwrap_or(std::cmp::Ordering::Equal));
            *out = win[m];
        }
    }
    // Keep only spectral peaks standing above the frame's own floor: the harmonics of a voice
    // or instrument, not noise (snares, hats, reverb wash).
    let band_total: Vec<f32> = h.iter().map(|r| r.iter().sum()).collect();
    let mut sorted = Vec::with_capacity(used.len());
    for row in h.iter_mut() {
        sorted.clear();
        sorted.extend(used.iter().map(|&b| row[b]));
        let m = sorted.len() / 2;
        sorted.select_nth_unstable_by(m, |a, c| a.partial_cmp(c).unwrap_or(std::cmp::Ordering::Equal));
        let floor = 1.4 * sorted[m];
        row.iter_mut().for_each(|v| *v = (*v - floor).max(0.0));
    }
    let total: Vec<f32> = h.iter().map(|r| r.iter().sum()).collect();
    let reference = percentile(&band_total, 0.95).max(1e-9);
    // 2. Movement: spectral change 40 ms apart.
    let mut change = vec![0f32; frames];
    for t in 2..frames {
        let diff: f32 = (0..VOCAL_BANDS).map(|b| (h[t][b] - h[t - 2][b]).abs()).sum();
        change[t] = diff / (total[t] + total[t - 2] + 1e-9);
    }
    // Centred half-second average.
    let reach = (VOCAL_FPS * 0.25) as usize;
    let mut prefix = vec![0f32; frames + 1];
    for t in 0..frames {
        prefix[t + 1] = prefix[t] + change[t];
    }
    let moving: Vec<f32> = (0..frames)
        .map(|t| {
            let (a, b) = (t.saturating_sub(reach), (t + reach + 1).min(frames));
            (prefix[b] - prefix[a]) / (b - a) as f32
        })
        .collect();
    // 3. Weighted by the tonal share of the band (small for drums and noise) and by level, so
    //    quiet passages and fades do not count.
    let score: Vec<f32> = (0..frames)
        .map(|t| {
            let tonal = (total[t] / (band_total[t] + 1e-9) / 0.5).min(1.0);
            let level = (band_total[t] / (0.3 * reference)).min(1.0);
            moving[t] * tonal * level
        })
        .collect();
    // 10 values per second.
    let per = (VOCAL_FPS / VOCAL_RATE) as usize;
    let values = score
        .chunks(per)
        .map(|c| {
            let v = c.iter().sum::<f32>() / c.len() as f32 / VOCAL_FULL_SCALE;
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        })
        .collect();
    VocalEnvelope { rate: VOCAL_RATE, values }
}

// ------------------------------------------------------------------------------------------------
// Key detection
// ------------------------------------------------------------------------------------------------

/// Krumhansl-Kessler key profiles.
const KK_MAJOR: [f64; 12] = [6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88];
const KK_MINOR: [f64; 12] = [6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17];
const MAJOR_NAMES: [&str; 12] = ["C", "Db", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B"];
const MINOR_NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "Bb", "B"];

/// Camelot code for a key: majors are "B", minors "A". C major = 8B, A minor = 8A.
pub fn camelot_for(tonic: u8, minor: bool) -> String {
    let pc = tonic as usize % 12;
    let major_pc = if minor { (pc + 3) % 12 } else { pc };
    let number = (major_pc * 7 + 7) % 12 + 1;
    format!("{}{}", number, if minor { 'A' } else { 'B' })
}

pub fn key_name(tonic: u8, minor: bool) -> String {
    let pc = tonic as usize % 12;
    if minor { format!("{} minor", MINOR_NAMES[pc]) } else { format!("{} major", MAJOR_NAMES[pc]) }
}

fn pearson(a: &[f64; 12], b: &[f64; 12]) -> f64 {
    let ma = a.iter().sum::<f64>() / 12.0;
    let mb = b.iter().sum::<f64>() / 12.0;
    let mut num = 0.0;
    let mut da = 0.0;
    let mut db = 0.0;
    for i in 0..12 {
        num += (a[i] - ma) * (b[i] - mb);
        da += (a[i] - ma).powi(2);
        db += (b[i] - mb).powi(2);
    }
    num / (da.sqrt() * db.sqrt()).max(1e-12)
}

/// Track-level 12-bin chromagram from spectral peaks of long Hann frames.
pub(crate) fn chromagram(x: &[f32], rate: u32) -> [f64; 12] {
    let frame = if rate > 32_000 { 16_384 } else { 8_192 };
    let hop = frame / 2;
    let window = hann(frame);
    let fft = FftPlanner::<f32>::new().plan_fft_forward(frame);
    let mut buf = vec![Complex32::new(0.0, 0.0); frame];
    let mut scratch = vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()];
    let mut mags = vec![0f32; frame / 2 + 1];
    let df = rate as f64 / frame as f64;
    let k_lo = (55.0 / df).floor().max(2.0) as usize;
    let k_hi = ((4200.0 / df).ceil() as usize).min(frame / 2 - 1);
    let mut chroma = [0f64; 12];
    let mut start = 0usize;
    while start + frame <= x.len().max(frame) {
        let mut energy = 0.0f32;
        for i in 0..frame {
            let v = x.get(start + i).copied().unwrap_or(0.0);
            energy += v * v;
            buf[i] = Complex32::new(v * window[i], 0.0);
        }
        start += hop;
        if energy / (frame as f32) < 1e-6 {
            if start + frame > x.len() {
                break;
            }
            continue;
        }
        fft.process_with_scratch(&mut buf, &mut scratch);
        let mut frame_max = 0f32;
        for k in 0..mags.len() {
            mags[k] = buf[k].norm();
            frame_max = frame_max.max(mags[k]);
        }
        let mut c = [0f64; 12];
        for k in k_lo..=k_hi {
            let m = mags[k];
            if m <= mags[k - 1] || m < mags[k + 1] || m < frame_max * 0.02 {
                continue;
            }
            // Parabolic interpolation on log magnitude for a precise peak frequency.
            let (a, b, cc) = ((mags[k - 1] + 1e-9).ln(), (m + 1e-9).ln(), (mags[k + 1] + 1e-9).ln());
            let den = a - 2.0 * b + cc;
            let delta = if den.abs() > 1e-12 { 0.5 * (a - cc) / den } else { 0.0 };
            let f = (k as f64 + delta as f64) * df;
            if f <= 0.0 {
                continue;
            }
            let midi = 69.0 + 12.0 * (f / 440.0).log2();
            let nearest = midi.round();
            let dev = midi - nearest;
            let w = (std::f64::consts::PI * dev).cos().powi(2);
            let pc = (nearest as i64).rem_euclid(12) as usize;
            c[pc] += w * m as f64;
        }
        let cmax = c.iter().copied().fold(0.0, f64::max);
        if cmax > 0.0 {
            for i in 0..12 {
                chroma[i] += c[i] / cmax;
            }
        }
        if start + frame > x.len() {
            break;
        }
    }
    chroma
}

pub fn estimate_key(x: &[f32], rate: u32) -> KeyEstimate {
    let chroma = chromagram(x, rate);
    let mut scores: Vec<(f64, u8, bool)> = Vec::with_capacity(24);
    for tonic in 0..12u8 {
        let mut maj = [0f64; 12];
        let mut min = [0f64; 12];
        for i in 0..12 {
            maj[(i + tonic as usize) % 12] = KK_MAJOR[i];
            min[(i + tonic as usize) % 12] = KK_MINOR[i];
        }
        scores.push((pearson(&chroma, &maj), tonic, false));
        scores.push((pearson(&chroma, &min), tonic, true));
    }
    scores.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let (best, tonic, minor) = scores[0];
    let confidence = if chroma.iter().all(|&v| v == 0.0) { 0.0 } else { (best - scores[1].0).max(0.0) as f32 };
    KeyEstimate { tonic, minor, camelot: camelot_for(tonic, minor), name: key_name(tonic, minor), confidence }
}

#[cfg(test)]
mod tests {

    /// Synthetic arrangement at 128 bpm: drums (kick, snare, hats), optional chord pads that change
    /// every bar, optional "singer" (harmonic voice, notes every half beat with glides, vibrato,
    /// syllable envelopes) singing 3 bars then resting 1.
    fn arrangement(secs: f64, pads: bool, singer: bool, seed: u64) -> Vec<f32> {
        use std::f64::consts::PI;
        let sr = ANALYSIS_RATE as f64;
        let n = (secs * sr) as usize;
        let beat = 60.0 / 128.0;
        let mut x = vec![0f32; n];
        let mut rng = seed | 1;
        let mut rand = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng >> 11) as f64 / (1u64 << 53) as f64
        };
        let chords = [[220.0, 261.6, 329.6], [174.6, 220.0, 261.6], [196.0, 246.9, 293.7], [164.8, 196.0, 246.9]];
        // Melody: a note every half beat, wandering by a few semitones.
        let mut notes = Vec::new();
        let mut midi = 62.0f64;
        let half_beats = (secs / (beat / 2.0)) as usize + 1;
        for _ in 0..half_beats {
            midi = (midi + (rand() * 9.0 - 4.0).round()).clamp(55.0, 70.0);
            notes.push(440.0 * 2f64.powf((midi - 69.0) / 12.0));
        }
        let mut phase = 0.0f64;
        let mut freq = notes[0];
        for (i, v) in x.iter_mut().enumerate() {
            let t = i as f64 / sr;
            let in_beat = t % beat;
            let beat_i = (t / beat) as usize;
            let mut s = 0.0;
            s += 0.7 * (-in_beat * 9.0).exp() * (2.0 * PI * (50.0 + 80.0 * (-in_beat * 30.0).exp()) * in_beat).sin();
            let noise = rand() * 2.0 - 1.0;
            if beat_i % 2 == 1 {
                s += 0.35 * (-in_beat * 18.0).exp() * noise;
            }
            s += 0.06 * (-(t % (beat / 2.0)) * 70.0).exp() * noise;
            if pads {
                let chord = chords[(t / (4.0 * beat)) as usize % 4];
                for f in chord {
                    for h in 1..=4 {
                        s += 0.05 / h as f64 * (2.0 * PI * f * h as f64 * t).sin();
                    }
                }
            }
            let bar = (t / (4.0 * beat)) as usize;
            if singer && bar % 4 != 3 {
                let hb = (t / (beat / 2.0)) as usize;
                let target = notes[hb.min(notes.len() - 1)];
                freq += (target - freq) * 0.004; // glide
                let vib = 1.0 + 0.012 * (2.0 * PI * 5.5 * t).sin();
                phase += 2.0 * PI * freq * vib / sr;
                let in_note = t % (beat / 2.0);
                let syl = (in_note / 0.02).min(1.0) * (-(in_note) * 3.0).exp() * if in_note > beat / 2.0 - 0.05 { 0.2 } else { 1.0 };
                let mut voice = 0.0;
                for h in 1..=8 {
                    voice += (0.8f64).powi(h - 1) * (phase * h as f64).sin();
                }
                s += 0.16 * syl * voice;
            }
            *v = (s * 0.8) as f32;
        }
        x
    }

    fn vocal_mean(env: &VocalEnvelope, a: f64, b: f64) -> f64 {
        let (i, j) = ((a * env.rate) as usize, ((b * env.rate) as usize).min(env.values.len()));
        env.values[i..j].iter().map(|&v| v as f64 / 255.0).sum::<f64>() / (j - i) as f64
    }

    #[test]
    fn vocal_envelope_finds_the_singer_not_the_drums_or_pads() {
        let bar = 4.0 * 60.0 / 128.0;
        let secs = 16.0 * bar;
        let drums = vocal_envelope(&arrangement(secs, false, false, 1), ANALYSIS_RATE);
        let pads = vocal_envelope(&arrangement(secs, true, false, 2), ANALYSIS_RATE);
        let sung = vocal_envelope(&arrangement(secs, true, true, 3), ANALYSIS_RATE);
        assert_eq!(sung.rate, VOCAL_RATE);
        let whole = |e: &VocalEnvelope| vocal_mean(e, 0.5, secs - 0.5);
        // Sung bars (0-2 of every 4) vs resting bars (3).
        let singing: f64 = (0..4).map(|k| vocal_mean(&sung, (4 * k) as f64 * bar + 0.3, (4 * k + 3) as f64 * bar - 0.3)).sum::<f64>() / 4.0;
        let resting: f64 = (0..4).map(|k| vocal_mean(&sung, (4 * k + 3) as f64 * bar + 0.4, (4 * k + 4) as f64 * bar - 0.4)).sum::<f64>() / 4.0;
        eprintln!("vocal: drums {:.3} pads {:.3} singing {singing:.3} resting {resting:.3}", whole(&drums), whole(&pads));
        assert!(whole(&drums) < 0.15, "drums {}", whole(&drums));
        assert!(whole(&pads) < 0.2, "pads {}", whole(&pads));
        assert!(singing > 0.5, "singing {singing}");
        assert!(resting < 0.25, "resting {resting}");
    }

    use super::*;

    const SR: u32 = ANALYSIS_RATE;

    /// Synthetic kick drum (pitch-swept sine with exponential decay) on every beat, accented on
    /// downbeats, plus a hi-hat noise burst on off-beats.
    fn drum_loop(bpm: f64, secs: f64, offset: f64, accent_phase: usize) -> Vec<f32> {
        let n = (secs * SR as f64) as usize;
        let mut x = vec![0f32; n];
        let period = 60.0 / bpm;
        let mut rng: u32 = 0x1234_5678;
        let mut beat = 0usize;
        let mut t0 = offset;
        while t0 < secs {
            let start = (t0 * SR as f64) as usize;
            let accent = if beat % 4 == accent_phase { 1.0 } else { 0.55 };
            let mut phase = 0.0f64;
            for i in 0..(0.25 * SR as f64) as usize {
                if start + i >= n {
                    break;
                }
                let t = i as f64 / SR as f64;
                let f = 50.0 + 100.0 * (-t * 30.0).exp();
                phase += 2.0 * std::f64::consts::PI * f / SR as f64;
                x[start + i] += (accent * 0.8 * (-t * 12.0).exp() * phase.sin()) as f32;
            }
            // Off-beat hat.
            let hs = ((t0 + period / 2.0) * SR as f64) as usize;
            for i in 0..(0.04 * SR as f64) as usize {
                if hs + i >= n {
                    break;
                }
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                let noise = (rng as f32 / u32::MAX as f32) * 2.0 - 1.0;
                let t = i as f32 / SR as f32;
                x[hs + i] += 0.12 * noise * (-t * 90.0).exp();
            }
            beat += 1;
            t0 += period;
        }
        x
    }

    fn chord_signal(chords: &[(&[f64], f64)], secs_each: f64) -> Vec<f32> {
        let mut out = Vec::new();
        for (freqs, bass) in chords {
            let n = (secs_each * SR as f64) as usize;
            for i in 0..n {
                let t = i as f64 / SR as f64;
                let mut v = 0.0;
                for &f in freqs.iter() {
                    for h in 1..=4 {
                        v += 0.12 / h as f64 * (2.0 * std::f64::consts::PI * f * h as f64 * t).sin();
                    }
                }
                v += 0.2 * (2.0 * std::f64::consts::PI * bass * t).sin();
                out.push((v * 0.8) as f32);
            }
        }
        out
    }

    fn midi(n: i32) -> f64 {
        440.0 * 2f64.powf((n as f64 - 69.0) / 12.0)
    }

    #[test]
    fn camelot_mapping_matches_wheel() {
        assert_eq!(camelot_for(0, false), "8B"); // C major
        assert_eq!(camelot_for(9, true), "8A"); // A minor
        assert_eq!(camelot_for(7, false), "9B"); // G major
        assert_eq!(camelot_for(4, true), "9A"); // E minor
        assert_eq!(camelot_for(1, false), "3B"); // Db major
        assert_eq!(camelot_for(10, true), "3A"); // Bb minor
        assert_eq!(camelot_for(11, false), "1B"); // B major
        assert_eq!(camelot_for(8, true), "1A"); // G# minor
        assert_eq!(camelot_for(6, true), "11A"); // F# minor
        assert_eq!(camelot_for(5, false), "7B"); // F major
    }

    #[test]
    fn detects_tempo_and_grid_on_drum_loops() {
        for &(bpm, offset) in &[(128.0, 0.137), (96.0, 0.05), (174.0, 0.21), (122.5, 0.3), (140.0, 0.0), (110.0, 0.41)] {
            let x = drum_loop(bpm, 40.0, offset, 0);
            let r = analyze(&x, SR);
            assert!((r.grid.bpm - bpm).abs() < 0.3, "expected {bpm}, got {}", r.grid.bpm);
            // Grid phase: some beat must land within 12 ms of the true kick onset.
            let period = 60.0 / bpm;
            let err = r
                .grid
                .beats
                .iter()
                .map(|&b| {
                    let d = (b - offset).rem_euclid(period);
                    d.min(period - d)
                })
                .fold(f64::MAX, f64::min);
            assert!(err < 0.005, "bpm {bpm}: grid phase error {err}");
        }
    }

    #[test]
    fn detects_downbeat_from_accents() {
        let bpm = 124.0;
        let offset = 0.1;
        let x = drum_loop(bpm, 40.0, offset, 2);
        let r = analyze(&x, SR);
        let period = 60.0 / bpm;
        let true_downbeat = offset + 2.0 * period;
        let d0 = r.grid.downbeats[0];
        let bars = (d0 - true_downbeat) / (4.0 * period);
        assert!((bars - bars.round()).abs() < 0.05, "downbeat {d0} vs {true_downbeat}");
    }

    #[test]
    fn detects_minor_and_major_keys() {
        // A minor: Am - Dm - Em - Am with bass roots.
        let am = [midi(57), midi(60), midi(64)];
        let dm = [midi(62), midi(65), midi(69)];
        let em = [midi(64), midi(67), midi(71)];
        let x = chord_signal(&[(&am, midi(45)), (&dm, midi(50)), (&em, midi(52)), (&am, midi(45))], 2.0);
        let k = estimate_key(&x, SR);
        assert_eq!(k.camelot, "8A", "got {} ({})", k.camelot, k.name);

        // E major: E - A - B - E.
        let e = [midi(64), midi(68), midi(71)];
        let a = [midi(69), midi(73), midi(76)];
        let b = [midi(71), midi(75), midi(78)];
        let x = chord_signal(&[(&e, midi(40)), (&a, midi(45)), (&b, midi(47)), (&e, midi(40))], 2.0);
        let k = estimate_key(&x, SR);
        assert_eq!(k.camelot, "12B", "got {} ({})", k.camelot, k.name);

        // F# minor: F#m - Bm - C#m - F#m.
        let fsm = [midi(66), midi(69), midi(73)];
        let bm = [midi(71), midi(74), midi(78)];
        let csm = [midi(61), midi(64), midi(68)];
        let x = chord_signal(&[(&fsm, midi(42)), (&bm, midi(47)), (&csm, midi(49)), (&fsm, midi(42))], 2.0);
        let k = estimate_key(&x, SR);
        assert_eq!(k.camelot, "11A", "got {} ({})", k.camelot, k.name);
    }

    #[test]
    fn three_band_peaks_follow_frequency_content() {
        let make = |f: f64| -> Vec<f32> {
            (0..SR as usize * 2).map(|i| (0.5 * (2.0 * std::f64::consts::PI * f * i as f64 / SR as f64).sin()) as f32).collect()
        };
        let mean = |v: &[u8]| v[50..v.len() - 50].iter().map(|&x| x as f64).sum::<f64>() / (v.len() - 100) as f64;
        let bass = analyze(&make(80.0), SR).peaks;
        assert!((bass.rate - 150.0).abs() < 1e-9);
        assert!((bass.low.len() as f64 - 300.0).abs() <= 2.0);
        assert!(mean(&bass.low) > 150.0 && mean(&bass.mid) < 40.0 && mean(&bass.high) < 30.0);
        let mid = analyze(&make(1000.0), SR).peaks;
        assert!(mean(&mid.mid) > 120.0 && mean(&mid.low) < 40.0 && mean(&mid.high) < 30.0);
        let high = analyze(&make(9000.0), SR).peaks;
        assert!(mean(&high.high) > 100.0 && mean(&high.low) < 30.0 && mean(&high.mid) < 40.0);
    }

    #[test]
    fn loudness_tracks_level() {
        let a: Vec<f32> = (0..SR as usize).map(|i| 0.5 * ((i as f32) * 0.05).sin()).collect();
        let b: Vec<f32> = a.iter().map(|s| s * 0.25).collect();
        let la = loudness_db(&a, SR);
        let lb = loudness_db(&b, SR);
        assert!(((la - lb) - 12.04).abs() < 0.1, "{la} {lb}");
    }
}
