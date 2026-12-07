//! Phrase structure of a track.
//!
//! Dance music is built from 8-bar phrases (grouped into 16/32-bar sections): drums drop out,
//! the bass enters, a breakdown starts, all on a phrase line. DJs start a blend on a phrase line
//! of the outgoing track and bring the incoming track in on one of its own, so both tracks'
//! changes keep landing together. Real DJ mixes show the same thing: cue points sit on phrase
//! boundaries (Kim et al., ISMIR 2020, "A computational analysis of real-world DJ mixes").
//!
//! A track's phrase grid does not always start on its first downbeat (pickup bars, odd-length
//! intros). It is found from the music itself: the bar-to-bar change in bass and overall energy
//! peaks on phrase lines, so the grid offset that collects the most change wins.

/// Phrase length used when the music supports it.
pub const PHRASE_BARS: usize = 8;

/// Bar-level phrase grid of one track. Bar `k` starts at beat `downbeat_phase + 4k`.
#[derive(Debug, Clone, PartialEq)]
pub struct PhraseGrid {
    /// Phrase length in bars: 8, or 4 when changes come every 4 bars.
    pub length: usize,
    /// First bar index that starts a phrase (`0..length`).
    pub offset: usize,
    /// Whether the music clearly shows this grid. When false, callers keep their plain
    /// downbeat-based behaviour.
    pub confident: bool,
    /// Normalised (≈1.0 typical) bass energy per bar.
    pub low: Vec<f64>,
    /// Normalised overall energy per bar.
    pub total: Vec<f64>,
}

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 }
}

/// Energy that marks a section: the bass and kick weigh most, the rest of the mix counts too.
fn level(low: f64, total: f64) -> f64 {
    0.4 * low + 0.6 * total
}

impl PhraseGrid {
    /// Detect the grid from per-bar `(low, total)` energy.
    pub fn detect(low: Vec<f64>, total: Vec<f64>) -> Self {
        let n = low.len().min(total.len());
        let mut grid = PhraseGrid { length: PHRASE_BARS, offset: 0, confident: false, low, total };
        if n < 2 * PHRASE_BARS {
            return grid;
        }
        let nov = grid.novelty();
        let score = |len: usize, o: usize| -> f64 {
            let picks: Vec<f64> = (1..n).filter(|k| k % len == o).map(|k| nov[k]).collect();
            mean(&picks)
        };
        let overall = mean(&nov[1..]);
        let mut ranked: Vec<(usize, f64)> = (0..PHRASE_BARS).map(|o| (o, score(PHRASE_BARS, o))).collect();
        ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let (best, best_score) = ranked[0];
        grid.offset = best;
        // The 8-bar grid shifted by half a phrase explains the music just as well: changes come
        // every 4 bars, so use a 4-bar grid.
        let half = (best + PHRASE_BARS / 2) % PHRASE_BARS;
        let half_score = score(PHRASE_BARS, half);
        if half_score >= 0.8 * best_score {
            grid.length = PHRASE_BARS / 2;
            grid.offset = best % grid.length;
        }
        let chosen = score(grid.length, grid.offset);
        let runner_up = (0..grid.length).filter(|&o| o != grid.offset).map(|o| score(grid.length, o)).fold(0.0, f64::max);
        // Strong changes on at least two grid lines, clearly above the rest of the bars.
        let strong = (1..n).filter(|k| k % grid.length == grid.offset && nov[*k] >= 0.25).count();
        grid.confident = overall > 1e-6 && chosen >= 1.6 * overall && chosen >= 1.25 * runner_up && strong >= 2;
        grid
    }

    pub fn bars(&self) -> usize {
        self.low.len().min(self.total.len())
    }

    /// How much the music changes at the start of each bar (index 0 is 0). Combines the change
    /// between the two bars either side (section-level) with the change from the previous bar
    /// (sharp onsets such as a drop).
    pub fn novelty(&self) -> Vec<f64> {
        let n = self.bars();
        let e: Vec<f64> = (0..n).map(|k| level(self.low[k], self.total[k])).collect();
        let mut nov = vec![0.0; n];
        for k in 1..n {
            let before = mean(&e[k.saturating_sub(2)..k]);
            let after = mean(&e[k..(k + 2).min(n)]);
            nov[k] = 0.6 * (after - before).abs() + 0.4 * (e[k] - e[k - 1]).abs();
        }
        nov
    }

    pub fn is_boundary(&self, bar: usize) -> bool {
        bar % self.length == self.offset
    }

    /// Mean section energy over bars `a..b` (clamped to the track).
    pub fn energy(&self, a: usize, b: usize) -> f64 {
        let n = self.bars();
        let (a, b) = (a.min(n), b.min(n));
        if b <= a {
            return 0.0;
        }
        mean(&(a..b).map(|k| level(self.low[k], self.total[k])).collect::<Vec<_>>())
    }

    /// If the music from `bar` until `end_bar` is a clearly quieter tail that never comes back
    /// (an outro), how much quieter it is than the phrase before (before / after ≥ 1); else None.
    /// A mid-track breakdown is not an outro because the energy returns.
    pub fn outro_drop(&self, bar: usize, end_bar: usize) -> Option<f64> {
        let len = PHRASE_BARS;
        if bar < len || end_bar <= bar + 3 {
            return None;
        }
        let before = self.energy(bar - len, bar);
        let after = self.energy(bar, end_bar);
        if before <= 1e-6 {
            return None;
        }
        let loudest_phrase = (bar..end_bar).step_by(len).map(|a| self.energy(a, (a + len).min(end_bar))).fold(0.0, f64::max);
        (after < 0.72 * before && loudest_phrase < 0.85 * before).then(|| before / after.max(1e-3))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bars whose energy changes on an 8-bar grid starting at `offset`: each phrase alternates
    /// between a full section and a stripped one.
    fn phrased(bars: usize, offset: usize) -> (Vec<f64>, Vec<f64>) {
        let mut low = Vec::new();
        let mut total = Vec::new();
        for k in 0..bars {
            let phrase = if k < offset { 0 } else { (k - offset) / 8 + 1 };
            let full = phrase % 2 == 1;
            low.push(if full { 1.2 } else { 0.2 });
            total.push(if full { 1.1 } else { 0.5 });
        }
        (low, total)
    }

    #[test]
    fn finds_an_offset_phrase_grid() {
        for offset in [0, 2, 3, 6] {
            let (l, t) = phrased(80, offset);
            let g = PhraseGrid::detect(l, t);
            assert!(g.confident, "offset {offset}");
            assert_eq!((g.length, g.offset), (8, offset % 8), "offset {offset}");
        }
    }

    #[test]
    fn changes_every_four_bars_give_a_four_bar_grid() {
        let low: Vec<f64> = (0..64).map(|k| if (k / 4) % 2 == 0 { 1.0 } else { 0.3 }).collect();
        let g = PhraseGrid::detect(low.clone(), low);
        assert_eq!(g.length, 4);
        assert_eq!(g.offset, 0);
        assert!(g.confident);
    }

    #[test]
    fn flat_music_is_not_confident() {
        let g = PhraseGrid::detect(vec![1.0; 64], vec![1.0; 64]);
        assert!(!g.confident);
        // A short track has too few phrases to tell.
        let (l, t) = phrased(12, 3);
        assert!(!PhraseGrid::detect(l, t).confident);
    }

    #[test]
    fn noise_does_not_fake_a_grid() {
        // Deterministic pseudo-random energy with no phrase structure.
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            0.6 + (x % 1000) as f64 / 2500.0
        };
        let low: Vec<f64> = (0..96).map(|_| next()).collect();
        let total: Vec<f64> = (0..96).map(|_| next()).collect();
        assert!(!PhraseGrid::detect(low, total).confident);
    }

    #[test]
    fn outro_is_a_tail_that_stays_quiet() {
        // 48 full bars, an 8-bar breakdown, 16 full bars, then a 16-bar quiet outro.
        let mut e = vec![1.0; 48];
        e.extend([0.3; 8]);
        e.extend([1.0; 16]);
        e.extend([0.35; 16]);
        let g = PhraseGrid::detect(e.clone(), e);
        assert!(g.outro_drop(72, 88).is_some(), "outro start");
        assert!(g.outro_drop(48, 88).is_none(), "breakdown: the energy comes back");
        assert!(g.outro_drop(64, 88).is_none(), "a full phrase still follows");
    }
}
