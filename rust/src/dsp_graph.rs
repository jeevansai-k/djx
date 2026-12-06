//! DSP building blocks: automation curve evaluation, RBJ biquads, the per-deck chain
//! (low-shelf EQ -> high-pass -> low-pass -> gain), a pitch-locked WSOLA time stretcher and a
//! soft-knee look-ahead peak limiter.

use crate::api::CurveNode;
use crate::decoder::DecodedAudio;

// ------------------------------------------------------------------------------------------------
// Automation curves
// ------------------------------------------------------------------------------------------------

/// Neutral curve values: full volume, flat EQ, filter off.
pub const NEUTRAL_VOLUME: f64 = 1.0;
pub const NEUTRAL_EQ: f64 = 1.0;
pub const NEUTRAL_FX: f64 = 0.5;

/// Evaluate a breakpoint curve at `x` (0..1 across the overlap).
///
/// Nodes are sorted by x. A node with `step = true` holds its value until the next node and then
/// jumps (a 90-degree step); otherwise the segment is a linear ramp. Outside the node range the
/// first/last values are held.
pub fn eval_curve(nodes: &[CurveNode], x: f64, default: f64) -> f64 {
    match nodes.len() {
        0 => return default,
        1 => return nodes[0].y.clamp(0.0, 1.0),
        _ => {}
    }
    if x <= nodes[0].x {
        return nodes[0].y.clamp(0.0, 1.0);
    }
    for pair in nodes.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if x < b.x {
            if a.step {
                return a.y.clamp(0.0, 1.0);
            }
            let span = b.x - a.x;
            if span <= 1e-12 {
                return b.y.clamp(0.0, 1.0);
            }
            let t = (x - a.x) / span;
            return (a.y + (b.y - a.y) * t).clamp(0.0, 1.0);
        }
    }
    nodes[nodes.len() - 1].y.clamp(0.0, 1.0)
}

/// Sort nodes, clamp into [0,1] and make sure the curve spans the full overlap.
pub fn normalize_curve(nodes: &mut Vec<CurveNode>, default: f64) {
    for n in nodes.iter_mut() {
        n.x = n.x.clamp(0.0, 1.0);
        n.y = n.y.clamp(0.0, 1.0);
    }
    nodes.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
    if nodes.is_empty() {
        nodes.push(CurveNode { x: 0.0, y: default, step: false });
        nodes.push(CurveNode { x: 1.0, y: default, step: false });
        return;
    }
    if nodes[0].x > 0.0 {
        let y = nodes[0].y;
        nodes.insert(0, CurveNode { x: 0.0, y, step: false });
    }
    if nodes[nodes.len() - 1].x < 1.0 {
        let y = nodes[nodes.len() - 1].y;
        nodes.push(CurveNode { x: 1.0, y, step: false });
    }
}

/// Volume curve value -> linear gain. Equal-power taper: two crossing linear ramps keep total
/// power constant (sin^2 + cos^2 = 1).
pub fn volume_gain(y: f64) -> f64 {
    (std::f64::consts::FRAC_PI_2 * y.clamp(0.0, 1.0)).sin()
}

/// Yellow EQ curve -> low-shelf gain: 1.0 = 0 dB, 0.0 = -36 dB.
pub fn eq_gain_db(y: f64) -> f64 {
    -36.0 * (1.0 - y.clamp(0.0, 1.0))
}

/// Pink FX curve above 0.5 sweeps a high-pass from 20 Hz to 2.5 kHz.
pub fn hp_cutoff(y: f64) -> f64 {
    let t = ((y - 0.5) / 0.5).clamp(0.0, 1.0);
    20.0 * (2500.0f64 / 20.0).powf(t)
}

/// Pink FX curve below 0.5 sweeps a low-pass from 20 kHz down to 300 Hz.
pub fn lp_cutoff(y: f64) -> f64 {
    let t = ((0.5 - y) / 0.5).clamp(0.0, 1.0);
    20_000.0 * (300.0f64 / 20_000.0).powf(t)
}

// ------------------------------------------------------------------------------------------------
// Biquads (RBJ cookbook), transposed direct form II in f64
// ------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl BiquadCoeffs {
    pub const IDENTITY: BiquadCoeffs = BiquadCoeffs { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    fn normalized(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        BiquadCoeffs { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0 }
    }

    fn clamp_freq(sr: f64, f: f64) -> f64 {
        f.clamp(10.0, sr * 0.45)
    }

    pub fn low_shelf(sr: f64, f0: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 1e-6 {
            return Self::IDENTITY;
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * Self::clamp_freq(sr, f0) / sr;
        let (s, c) = w0.sin_cos();
        let slope = 1.0;
        let alpha = s / 2.0 * ((a + 1.0 / a) * (1.0 / slope - 1.0) + 2.0).sqrt();
        let sa = 2.0 * a.sqrt() * alpha;
        Self::normalized(
            a * ((a + 1.0) - (a - 1.0) * c + sa),
            2.0 * a * ((a - 1.0) - (a + 1.0) * c),
            a * ((a + 1.0) - (a - 1.0) * c - sa),
            (a + 1.0) + (a - 1.0) * c + sa,
            -2.0 * ((a - 1.0) + (a + 1.0) * c),
            (a + 1.0) + (a - 1.0) * c - sa,
        )
    }

    pub fn high_pass(sr: f64, f0: f64, q: f64) -> Self {
        let w0 = 2.0 * std::f64::consts::PI * Self::clamp_freq(sr, f0) / sr;
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * q);
        Self::normalized((1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }

    pub fn low_pass(sr: f64, f0: f64, q: f64) -> Self {
        let w0 = 2.0 * std::f64::consts::PI * Self::clamp_freq(sr, f0) / sr;
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * q);
        Self::normalized((1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }

    /// |H(e^jw)| in dB at frequency `f`.
    pub fn magnitude_db(&self, sr: f64, f: f64) -> f64 {
        let w = 2.0 * std::f64::consts::PI * f / sr;
        let (c1, s1) = (w.cos(), -w.sin());
        let (c2, s2) = ((2.0 * w).cos(), -(2.0 * w).sin());
        let nr = self.b0 + self.b1 * c1 + self.b2 * c2;
        let ni = self.b1 * s1 + self.b2 * s2;
        let dr = 1.0 + self.a1 * c1 + self.a2 * c2;
        let di = self.a1 * s1 + self.a2 * s2;
        10.0 * ((nr * nr + ni * ni) / (dr * dr + di * di)).log10()
    }
}

/// Stereo biquad section.
#[derive(Debug, Clone)]
pub struct Biquad {
    pub coeffs: BiquadCoeffs,
    z1: [f64; 2],
    z2: [f64; 2],
}

impl Default for Biquad {
    fn default() -> Self {
        Self { coeffs: BiquadCoeffs::IDENTITY, z1: [0.0; 2], z2: [0.0; 2] }
    }
}

impl Biquad {
    pub fn reset(&mut self) {
        self.z1 = [0.0; 2];
        self.z2 = [0.0; 2];
    }

    #[inline]
    pub fn tick(&mut self, ch: usize, x: f64) -> f64 {
        let c = &self.coeffs;
        let y = c.b0 * x + self.z1[ch];
        self.z1[ch] = c.b1 * x - c.a1 * y + self.z2[ch];
        self.z2[ch] = c.b2 * x - c.a2 * y;
        y
    }

    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        for (a, b) in l.iter_mut().zip(r.iter_mut()) {
            *a = self.tick(0, *a as f64) as f32;
            *b = self.tick(1, *b as f64) as f32;
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Deck chain: low-shelf (Yellow) -> high-pass / low-pass (Pink) -> gain (Cyan)
// ------------------------------------------------------------------------------------------------

/// Automation values for one deck at one instant: volume, eq, fx curve values in 0..1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeckParams {
    pub volume: f64,
    pub eq: f64,
    pub fx: f64,
}

impl DeckParams {
    pub const NEUTRAL: DeckParams = DeckParams { volume: NEUTRAL_VOLUME, eq: NEUTRAL_EQ, fx: NEUTRAL_FX };
    pub const SILENT: DeckParams = DeckParams { volume: 0.0, eq: NEUTRAL_EQ, fx: NEUTRAL_FX };
}

pub const SUB_BLOCK: usize = 64;
const SHELF_FREQ: f64 = 200.0;
const FILTER_Q: f64 = 0.9;

#[derive(Debug, Clone)]
pub struct DeckChain {
    sr: f64,
    shelf: Biquad,
    hp: Biquad,
    lp: Biquad,
    hp_on: bool,
    lp_on: bool,
    state: Option<DeckParams>,
    gain: f64,
    /// Static per-track gain (loudness normalisation), linear.
    pub trim: f64,
    smooth: f64,
}

impl DeckChain {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate as f64;
        // ~8 ms smoothing time constant per sub-block update: steps stay sharp but click-free.
        let smooth = 1.0 - (-(SUB_BLOCK as f64) / (0.008 * sr)).exp();
        Self {
            sr,
            shelf: Biquad::default(),
            hp: Biquad::default(),
            lp: Biquad::default(),
            hp_on: false,
            lp_on: false,
            state: None,
            gain: 0.0,
            trim: 1.0,
            smooth,
        }
    }

    /// Forget smoothing history so the next block starts exactly at its target values.
    pub fn reset(&mut self) {
        self.state = None;
        self.shelf.reset();
        self.hp.reset();
        self.lp.reset();
        self.hp_on = false;
        self.lp_on = false;
    }

    fn update_filters(&mut self, p: &DeckParams) {
        self.shelf.coeffs = BiquadCoeffs::low_shelf(self.sr, SHELF_FREQ, eq_gain_db(p.eq));
        let hp_needed = p.fx > 0.5 + 1e-4;
        let lp_needed = p.fx < 0.5 - 1e-4;
        if hp_needed {
            if !self.hp_on {
                self.hp.reset();
                self.hp_on = true;
            }
            self.hp.coeffs = BiquadCoeffs::high_pass(self.sr, hp_cutoff(p.fx), FILTER_Q);
        } else {
            self.hp_on = false;
        }
        if lp_needed {
            if !self.lp_on {
                self.lp.reset();
                self.lp_on = true;
            }
            self.lp.coeffs = BiquadCoeffs::low_pass(self.sr, lp_cutoff(p.fx), FILTER_Q);
        } else {
            self.lp_on = false;
        }
    }

    /// Process a stereo block in place. `params_at(offset)` returns the automation target for the
    /// sub-block starting at sample `offset`.
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32], mut params_at: impl FnMut(usize) -> DeckParams) {
        let n = l.len().min(r.len());
        let mut off = 0;
        while off < n {
            let end = (off + SUB_BLOCK).min(n);
            let target = params_at(off);
            let p = match self.state {
                None => {
                    self.gain = volume_gain(target.volume) * self.trim;
                    target
                }
                Some(prev) => {
                    let a = self.smooth;
                    DeckParams {
                        volume: prev.volume + (target.volume - prev.volume) * a,
                        eq: prev.eq + (target.eq - prev.eq) * a,
                        fx: prev.fx + (target.fx - prev.fx) * a,
                    }
                }
            };
            self.state = Some(p);
            self.update_filters(&p);
            let g0 = self.gain;
            let g1 = volume_gain(p.volume) * self.trim;
            let len = (end - off) as f64;
            let eq_flat = self.shelf.coeffs == BiquadCoeffs::IDENTITY;
            for i in off..end {
                let mut a = l[i] as f64;
                let mut b = r[i] as f64;
                if !eq_flat {
                    a = self.shelf.tick(0, a);
                    b = self.shelf.tick(1, b);
                }
                if self.hp_on {
                    a = self.hp.tick(0, a);
                    b = self.hp.tick(1, b);
                }
                if self.lp_on {
                    a = self.lp.tick(0, a);
                    b = self.lp.tick(1, b);
                }
                let g = g0 + (g1 - g0) * ((i - off) as f64 + 1.0) / len;
                l[i] = (a * g) as f32;
                r[i] = (b * g) as f32;
            }
            self.gain = g1;
            off = end;
        }
    }
}

// ------------------------------------------------------------------------------------------------
// WSOLA time stretcher (random access into a decoded track)
// ------------------------------------------------------------------------------------------------

/// Waveform-similarity overlap-add. Each call emits one synthesis hop whose content begins near the
/// requested source position; the frame start is shifted within a tolerance window to the offset
/// that best continues the previous frame, so pitch is preserved at any playback rate.
#[derive(Debug, Clone)]
pub struct Wsola {
    frame: usize,
    hop: usize,
    tolerance: usize,
    window: Vec<f32>,
    ola_l: Vec<f32>,
    ola_r: Vec<f32>,
    prev: Option<i64>,
    nat: Vec<f32>,
    cand: Vec<f32>,
}

impl Wsola {
    pub fn new(sample_rate: u32) -> Self {
        // ~43 ms frames, 75% overlap.
        let frame = if sample_rate > 64_000 { 4096 } else { 2048 };
        let hop = frame / 4;
        let window = (0..frame)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / frame as f32).cos())
            .collect();
        Self {
            frame,
            hop,
            tolerance: hop,
            window,
            ola_l: vec![0.0; frame],
            ola_r: vec![0.0; frame],
            prev: None,
            nat: Vec::new(),
            cand: Vec::new(),
        }
    }

    pub fn hop(&self) -> usize {
        self.hop
    }

    /// Discontinuous jump: the next frame is placed exactly, and the tails already in the
    /// overlap buffer crossfade into it (natural de-click).
    pub fn reset(&mut self) {
        self.prev = None;
    }

    /// Full reset including the overlap buffer (silence before the next frame).
    pub fn clear(&mut self) {
        self.prev = None;
        self.ola_l.iter_mut().for_each(|v| *v = 0.0);
        self.ola_r.iter_mut().for_each(|v| *v = 0.0);
    }

    fn mono_into(src: &DecodedAudio, start: i64, len: usize, step: usize, out: &mut Vec<f32>) {
        out.clear();
        let mut i = 0;
        while i < len {
            let (l, r) = src.frame(start + i as i64);
            out.push(l + r);
            i += step;
        }
    }

    fn correlate(a: &[f32], b: &[f32]) -> f64 {
        let mut num = 0.0f64;
        let mut ea = 0.0f64;
        let mut eb = 0.0f64;
        for (&x, &y) in a.iter().zip(b) {
            num += (x * y) as f64;
            ea += (x * x) as f64;
            eb += (y * y) as f64;
        }
        if ea <= 1e-12 || eb <= 1e-12 {
            return 0.0;
        }
        num / (ea * eb).sqrt()
    }

    fn search(&mut self, src: &DecodedAudio, target: i64, natural: i64) -> i64 {
        let overlap = self.frame - self.hop;
        let tol = self.tolerance as i64;
        // Coarse search: decimate by 4 in both lag and time.
        let mut nat = std::mem::take(&mut self.nat);
        let mut cand = std::mem::take(&mut self.cand);
        Self::mono_into(src, natural, overlap, 4, &mut nat);
        let mut best = (target, f64::MIN);
        let mut lag = -tol;
        while lag <= tol {
            Self::mono_into(src, target + lag, overlap, 4, &mut cand);
            let c = Self::correlate(&cand, &nat);
            if c > best.1 {
                best = (target + lag, c);
            }
            lag += 4;
        }
        // Fine search around the coarse optimum.
        Self::mono_into(src, natural, overlap, 2, &mut nat);
        let centre = best.0;
        for d in -3..=3i64 {
            let pos = centre + d;
            if (pos - target).abs() > tol {
                continue;
            }
            Self::mono_into(src, pos, overlap, 2, &mut cand);
            let c = Self::correlate(&cand, &nat);
            if c > best.1 {
                best = (pos, c);
            }
        }
        self.nat = nat;
        self.cand = cand;
        best.0
    }

    /// Emit `hop()` stereo frames whose content starts near source frame `pos`.
    /// `src = None` renders silence (tails still decay out of the overlap buffer).
    pub fn process(&mut self, src: Option<&DecodedAudio>, pos: f64, out_l: &mut [f32], out_r: &mut [f32]) {
        let hop = self.hop;
        debug_assert!(out_l.len() >= hop && out_r.len() >= hop);
        if let Some(src) = src {
            let target = pos.round() as i64;
            let start = match self.prev {
                Some(p) => {
                    let natural = p + hop as i64;
                    if natural == target { natural } else { self.search(src, target, natural) }
                }
                None => target,
            };
            let frames = src.frames() as i64;
            if start >= 0 && start + self.frame as i64 <= frames && src.channels == 2 {
                let s = &src.samples[start as usize * 2..(start as usize + self.frame) * 2];
                for i in 0..self.frame {
                    let w = self.window[i];
                    self.ola_l[i] += w * s[2 * i];
                    self.ola_r[i] += w * s[2 * i + 1];
                }
            } else {
                for i in 0..self.frame {
                    let (l, r) = src.frame(start + i as i64);
                    let w = self.window[i];
                    self.ola_l[i] += w * l;
                    self.ola_r[i] += w * r;
                }
            }
            self.prev = Some(start);
        } else {
            self.prev = None;
        }
        // Hann at 75% overlap sums to 2.
        for i in 0..hop {
            out_l[i] = self.ola_l[i] * 0.5;
            out_r[i] = self.ola_r[i] * 0.5;
        }
        self.ola_l.copy_within(hop.., 0);
        self.ola_r.copy_within(hop.., 0);
        let f = self.frame;
        self.ola_l[f - hop..].iter_mut().for_each(|v| *v = 0.0);
        self.ola_r[f - hop..].iter_mut().for_each(|v| *v = 0.0);
    }
}

// ------------------------------------------------------------------------------------------------
// Master limiter
// ------------------------------------------------------------------------------------------------

/// Soft-knee look-ahead peak limiter (stereo-linked).
#[derive(Debug, Clone)]
pub struct Limiter {
    threshold_db: f64,
    knee_db: f64,
    lookahead: usize,
    delay_l: Vec<f32>,
    delay_r: Vec<f32>,
    gains: Vec<f64>,
    pos: usize,
    gpos: usize,
    env: f64,
    attack: f64,
    release: f64,
}

impl Limiter {
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate as f64;
        let lookahead = ((0.002 * sr) as usize).max(16);
        Self {
            threshold_db: -1.0,
            knee_db: 6.0,
            lookahead,
            delay_l: vec![0.0; lookahead],
            delay_r: vec![0.0; lookahead],
            gains: vec![1.0; lookahead + 1],
            pos: 0,
            gpos: 0,
            env: 1.0,
            attack: (-1.0 / (0.0005 * sr)).exp(),
            release: (-1.0 / (0.15 * sr)).exp(),
        }
    }

    pub fn latency(&self) -> usize {
        self.lookahead
    }

    pub fn reset(&mut self) {
        self.delay_l.iter_mut().for_each(|v| *v = 0.0);
        self.delay_r.iter_mut().for_each(|v| *v = 0.0);
        self.gains.iter_mut().for_each(|v| *v = 1.0);
        self.env = 1.0;
    }

    /// Static gain computer: gain reduction (dB, <= 0) for a peak level.
    pub fn gain_reduction_db(&self, peak: f64) -> f64 {
        let x = 20.0 * peak.max(1e-12).log10();
        let over = x - self.threshold_db;
        let w = self.knee_db;
        if 2.0 * over < -w {
            0.0
        } else if 2.0 * over.abs() <= w {
            -(over + w / 2.0).powi(2) / (2.0 * w)
        } else {
            -over
        }
    }

    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        for i in 0..l.len().min(r.len()) {
            let peak = (l[i].abs().max(r[i].abs())) as f64;
            let target = 10f64.powf(self.gain_reduction_db(peak) / 20.0);
            // The window spans the delayed sample being output now and every newer one.
            self.gains[self.gpos] = target;
            self.gpos = (self.gpos + 1) % self.gains.len();
            let min_gain = self.gains.iter().copied().fold(1.0, f64::min);
            let coef = if min_gain < self.env { self.attack } else { self.release };
            self.env = coef * self.env + (1.0 - coef) * min_gain;
            let g = self.env;
            let dl = self.delay_l[self.pos];
            let dr = self.delay_r[self.pos];
            self.delay_l[self.pos] = l[i];
            self.delay_r[self.pos] = r[i];
            self.pos = (self.pos + 1) % self.lookahead;
            l[i] = ((dl as f64) * g).clamp(-1.0, 1.0) as f32;
            r[i] = ((dr as f64) * g).clamp(-1.0, 1.0) as f32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(x: f64, y: f64, step: bool) -> CurveNode {
        CurveNode { x, y, step }
    }

    #[test]
    fn curve_linear_and_step_segments() {
        let c = vec![node(0.0, 1.0, false), node(0.5, 0.0, false), node(1.0, 0.0, false)];
        assert!((eval_curve(&c, 0.25, 0.0) - 0.5).abs() < 1e-12);
        assert_eq!(eval_curve(&c, 0.75, 1.0), 0.0);
        let s = vec![node(0.0, 1.0, true), node(0.5, 0.0, false), node(1.0, 0.0, false)];
        assert_eq!(eval_curve(&s, 0.49, 0.0), 1.0);
        assert_eq!(eval_curve(&s, 0.5, 1.0), 0.0);
        assert_eq!(eval_curve(&[], 0.3, 0.42), 0.42);
        let mut unsorted = vec![node(0.8, 0.2, false), node(0.3, 0.9, false)];
        normalize_curve(&mut unsorted, 1.0);
        assert_eq!(unsorted.len(), 4);
        assert_eq!(unsorted[0].x, 0.0);
        assert_eq!(unsorted[3].x, 1.0);
    }

    #[test]
    fn curve_mappings() {
        assert_eq!(eq_gain_db(1.0), 0.0);
        assert_eq!(eq_gain_db(0.0), -36.0);
        assert!((hp_cutoff(1.0) - 2500.0).abs() < 1e-6);
        assert!((hp_cutoff(0.5) - 20.0).abs() < 1e-9);
        assert!((lp_cutoff(0.0) - 300.0).abs() < 1e-6);
        assert!((lp_cutoff(0.5) - 20_000.0).abs() < 1e-6);
        // Equal power at the crossover.
        let a = volume_gain(0.5);
        assert!((a * a + a * a - 1.0).abs() < 1e-12);
    }

    #[test]
    fn biquad_responses() {
        let sr = 48_000.0;
        let shelf = BiquadCoeffs::low_shelf(sr, 200.0, -36.0);
        assert!(shelf.magnitude_db(sr, 30.0) < -30.0, "{}", shelf.magnitude_db(sr, 30.0));
        assert!(shelf.magnitude_db(sr, 5000.0).abs() < 0.5);
        let hp = BiquadCoeffs::high_pass(sr, 2500.0, 0.707);
        assert!(hp.magnitude_db(sr, 100.0) < -50.0);
        assert!(hp.magnitude_db(sr, 15_000.0).abs() < 0.5);
        assert!((hp.magnitude_db(sr, 2500.0) + 3.01).abs() < 0.1);
        let lp = BiquadCoeffs::low_pass(sr, 300.0, 0.707);
        assert!(lp.magnitude_db(sr, 5000.0) < -45.0);
        assert!(lp.magnitude_db(sr, 40.0).abs() < 0.2);
    }

    #[test]
    fn biquad_filters_a_signal() {
        let sr = 48_000u32;
        let n = 48_000;
        let mut l: Vec<f32> = (0..n).map(|i| (2.0 * std::f32::consts::PI * 5000.0 * i as f32 / sr as f32).sin()).collect();
        let mut r = l.clone();
        let mut f = Biquad { coeffs: BiquadCoeffs::low_pass(sr as f64, 300.0, 0.707), ..Default::default() };
        f.process(&mut l, &mut r);
        let rms = (l[n / 2..].iter().map(|v| v * v).sum::<f32>() / (n / 2) as f32).sqrt();
        assert!(rms < 0.01, "rms {rms}");
    }

    #[test]
    fn deck_chain_applies_gain_and_bass_cut() {
        let sr = 48_000u32;
        let n = 48_000;
        let tone = |f: f32| -> Vec<f32> { (0..n).map(|i| 0.5 * (2.0 * std::f32::consts::PI * f * i as f32 / sr as f32).sin()).collect() };
        let rms = |v: &[f32]| (v[n / 2..].iter().map(|x| x * x).sum::<f32>() / (n / 2) as f32).sqrt();
        // Bass swapped out: 40 Hz is cut ~>30 dB, 3 kHz untouched.
        let mut chain = DeckChain::new(sr);
        let (mut l, mut r) = (tone(40.0), tone(40.0));
        chain.process(&mut l, &mut r, |_| DeckParams { volume: 1.0, eq: 0.0, fx: 0.5 });
        assert!(rms(&l) < 0.5 / std::f32::consts::SQRT_2 * 0.035);
        let mut chain = DeckChain::new(sr);
        let (mut l, mut r) = (tone(3000.0), tone(3000.0));
        chain.process(&mut l, &mut r, |_| DeckParams { volume: 0.5, eq: 0.0, fx: 0.5 });
        let expected = 0.5 / std::f32::consts::SQRT_2 * volume_gain(0.5) as f32;
        assert!((rms(&l) - expected).abs() < 0.01, "{} vs {expected}", rms(&l));
    }

    fn sine_track(freq: f32, sr: u32, secs: f32) -> DecodedAudio {
        let n = (sr as f32 * secs) as usize;
        let mut samples = Vec::with_capacity(n * 2);
        for i in 0..n {
            let v = 0.5 * (2.0 * std::f32::consts::PI * freq * i as f32 / sr as f32).sin();
            samples.push(v);
            samples.push(v);
        }
        DecodedAudio { sample_rate: sr, channels: 2, samples, codec: "test".into(), source_rate: sr }
    }

    fn zero_cross_freq(x: &[f32], sr: u32) -> f32 {
        let mut c = 0;
        for i in 1..x.len() {
            if (x[i - 1] <= 0.0) != (x[i] <= 0.0) {
                c += 1;
            }
        }
        c as f32 / 2.0 / (x.len() as f32 / sr as f32)
    }

    #[test]
    fn wsola_unity_rate_is_transparent() {
        let sr = 44_100;
        let src = sine_track(440.0, sr, 2.0);
        let mut w = Wsola::new(sr);
        let hop = w.hop();
        let mut out = Vec::new();
        let (mut l, mut r) = (vec![0.0; hop], vec![0.0; hop]);
        for k in 0..100 {
            w.process(Some(&src), (k * hop) as f64, &mut l, &mut r);
            out.extend_from_slice(&l);
        }
        // After the initial fade-in (one frame), output equals the source sample-for-sample.
        for (i, &o) in out.iter().enumerate().skip(2048) {
            let (s, _) = src.frame(i as i64);
            assert!((o - s).abs() < 1e-4, "sample {i}: {o} vs {s}");
        }
    }

    #[test]
    fn wsola_stretches_time_without_shifting_pitch() {
        let sr = 44_100;
        let src = sine_track(440.0, sr, 6.0);
        for &rate in &[0.85f64, 0.92, 1.08, 1.15] {
            let mut w = Wsola::new(sr);
            let hop = w.hop();
            let (mut l, mut r) = (vec![0.0; hop], vec![0.0; hop]);
            let mut out = Vec::new();
            let chunks = 150;
            for k in 0..chunks {
                w.process(Some(&src), k as f64 * hop as f64 * rate, &mut l, &mut r);
                out.extend_from_slice(&l);
            }
            let f = zero_cross_freq(&out[4096..], sr);
            assert!((f - 440.0).abs() < 4.0, "rate {rate}: pitch {f}");
            // Output duration is source duration / rate.
            let consumed = chunks as f64 * hop as f64 * rate;
            assert!(((out.len() as f64 * rate) - consumed).abs() < 1.0);
            // No dropouts: steady amplitude.
            let rms = (out[4096..].iter().map(|v| v * v).sum::<f32>() / (out.len() - 4096) as f32).sqrt();
            assert!((rms - 0.5 / std::f32::consts::SQRT_2).abs() < 0.05, "rate {rate}: rms {rms}");
        }
    }

    #[test]
    fn limiter_holds_peaks_below_ceiling() {
        let sr = 48_000;
        let mut lim = Limiter::new(sr);
        let n = 48_000;
        let mut l: Vec<f32> = (0..n).map(|i| 1.6 * (2.0 * std::f32::consts::PI * 100.0 * i as f32 / sr as f32).sin()).collect();
        let mut r = l.clone();
        lim.process(&mut l, &mut r);
        let peak = l[4800..].iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!(peak <= 0.95, "peak {peak}");
        assert!(peak > 0.7, "over-limited {peak}");
        // Quiet material passes untouched (after the look-ahead delay).
        let mut lim = Limiter::new(sr);
        let mut q: Vec<f32> = (0..n).map(|i| 0.2 * (i as f32 * 0.01).sin()).collect();
        let orig = q.clone();
        let mut q2 = q.clone();
        lim.process(&mut q, &mut q2);
        let d = lim.latency();
        for i in d..n {
            assert!((q[i] - orig[i - d]).abs() < 1e-6);
        }
    }
}
