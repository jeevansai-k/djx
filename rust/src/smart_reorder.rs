//! Harmonic + tempo playlist sequencing.
//!
//! Transition weights combine a Camelot-wheel compatibility score with a tempo-proximity score
//! (double/half time aware). The best open path through all tracks is found exactly with
//! Held-Karp dynamic programming for small playlists, otherwise with multi-start greedy
//! construction refined by 2-opt and Or-opt moves.

/// Parse "8A"/"12B" into (number 1..=12, minor).
pub fn parse_camelot(code: &str) -> Option<(u8, bool)> {
    let code = code.trim().to_ascii_uppercase();
    if code.len() < 2 {
        return None;
    }
    let (num, letter) = code.split_at(code.len() - 1);
    let n: u8 = num.parse().ok()?;
    if !(1..=12).contains(&n) {
        return None;
    }
    match letter {
        "A" => Some((n, true)),
        "B" => Some((n, false)),
        _ => None,
    }
}

/// Signed shortest step from `a` to `b` around the 12-position wheel (-5..=6).
fn wheel_step(a: u8, b: u8) -> i32 {
    let d = (b as i32 - a as i32).rem_euclid(12);
    if d > 6 { d - 12 } else { d }
}

/// Camelot compatibility of moving from key `a` to key `b`, 0..=100.
///
/// * same key 100, adjacent number (same letter) 90, relative major/minor 85,
/// * +2 "energy boost" 70, diagonal (+1 with letter change) 60, -2 55,
/// * everything else is a clash scored 20 or less.
pub fn camelot_score(a: &str, b: &str) -> f64 {
    let (Some((na, ma)), Some((nb, mb))) = (parse_camelot(a), parse_camelot(b)) else {
        return 50.0;
    };
    let step = wheel_step(na, nb);
    if ma == mb {
        match step {
            0 => 100.0,
            1 | -1 => 90.0,
            2 => 70.0,
            -2 => 55.0,
            s => (20.0 - 5.0 * (s.abs() - 3) as f64).max(0.0),
        }
    } else {
        match step {
            0 => 85.0,
            1 | -1 => 60.0,
            s => (15.0 - 5.0 * (s.abs() - 2) as f64).max(0.0),
        }
    }
}

/// Effective BPM distance allowing half/double-time mixing.
pub fn tempo_distance(a: f64, b: f64) -> f64 {
    if a <= 0.0 || b <= 0.0 {
        return 100.0;
    }
    [0.5, 1.0, 2.0].iter().map(|m| (a - b * m).abs()).fold(f64::MAX, f64::min)
}

/// Tempo proximity, 0..=100: flat within ±4 BPM, smooth roll-off to ±6, Gaussian decay beyond.
pub fn tempo_score(a: f64, b: f64) -> f64 {
    let d = tempo_distance(a, b);
    if d <= 4.0 {
        100.0
    } else if d <= 6.0 {
        let t = (d - 4.0) / 2.0;
        // Cosine ease from 100 down to 80.
        80.0 + 20.0 * 0.5 * (1.0 + (std::f64::consts::PI * t).cos())
    } else {
        80.0 * (-(d - 6.0).powi(2) / (2.0 * 5.0f64.powi(2))).exp()
    }
}

pub const KEY_WEIGHT: f64 = 0.6;
pub const TEMPO_WEIGHT: f64 = 0.4;

#[derive(Debug, Clone)]
pub struct ReorderTrack {
    pub camelot: String,
    pub bpm: f64,
}

/// Directed transition score i -> j.
pub fn transition_score(a: &ReorderTrack, b: &ReorderTrack) -> f64 {
    KEY_WEIGHT * camelot_score(&a.camelot, &b.camelot) + TEMPO_WEIGHT * tempo_score(a.bpm, b.bpm)
}

pub fn score_matrix(tracks: &[ReorderTrack]) -> Vec<Vec<f64>> {
    tracks
        .iter()
        .map(|a| tracks.iter().map(|b| transition_score(a, b)).collect())
        .collect()
}

pub fn path_score(order: &[usize], w: &[Vec<f64>]) -> f64 {
    order.windows(2).map(|p| w[p[0]][p[1]]).sum()
}

/// Exact maximum-weight Hamiltonian path (any start/end) via Held-Karp, O(n^2 2^n).
fn held_karp(w: &[Vec<f64>]) -> Vec<usize> {
    let n = w.len();
    let full = 1usize << n;
    let mut dp = vec![f64::NEG_INFINITY; full * n];
    let mut parent = vec![usize::MAX; full * n];
    for i in 0..n {
        dp[(1 << i) * n + i] = 0.0;
    }
    for mask in 1..full {
        for last in 0..n {
            let cur = dp[mask * n + last];
            if cur == f64::NEG_INFINITY || mask & (1 << last) == 0 {
                continue;
            }
            for next in 0..n {
                if mask & (1 << next) != 0 {
                    continue;
                }
                let nm = mask | (1 << next);
                let v = cur + w[last][next];
                if v > dp[nm * n + next] {
                    dp[nm * n + next] = v;
                    parent[nm * n + next] = last;
                }
            }
        }
    }
    let mut best_last = 0;
    for last in 1..n {
        if dp[(full - 1) * n + last] > dp[(full - 1) * n + best_last] {
            best_last = last;
        }
    }
    let mut order = Vec::with_capacity(n);
    let mut mask = full - 1;
    let mut cur = best_last;
    loop {
        order.push(cur);
        let p = parent[mask * n + cur];
        mask &= !(1 << cur);
        if p == usize::MAX {
            break;
        }
        cur = p;
    }
    order.reverse();
    order
}

fn greedy_from(start: usize, w: &[Vec<f64>]) -> Vec<usize> {
    let n = w.len();
    let mut used = vec![false; n];
    let mut order = vec![start];
    used[start] = true;
    while order.len() < n {
        let last = *order.last().expect("non-empty");
        let next = (0..n)
            .filter(|&j| !used[j])
            .max_by(|&a, &b| w[last][a].partial_cmp(&w[last][b]).unwrap_or(std::cmp::Ordering::Equal))
            .expect("unused remains");
        used[next] = true;
        order.push(next);
    }
    order
}

/// 2-opt (segment reversal) and Or-opt (segment relocation) local search until no improvement.
pub fn local_search(mut order: Vec<usize>, w: &[Vec<f64>]) -> Vec<usize> {
    let n = order.len();
    if n < 3 {
        return order;
    }
    let mut best = path_score(&order, w);
    let mut improved = true;
    let mut rounds = 0;
    while improved && rounds < 200 {
        improved = false;
        rounds += 1;
        // 2-opt: reverse order[i..=j]. The matrix is asymmetric, so rescore the whole path.
        for i in 0..n - 1 {
            for j in i + 1..n {
                order[i..=j].reverse();
                let s = path_score(&order, w);
                if s > best + 1e-9 {
                    best = s;
                    improved = true;
                } else {
                    order[i..=j].reverse();
                }
            }
        }
        // Or-opt: move a block of 1..=3 tracks elsewhere.
        for len in 1..=3usize.min(n - 1) {
            let mut i = 0;
            while i + len <= n {
                let block: Vec<usize> = order[i..i + len].to_vec();
                let mut rest: Vec<usize> = order[..i].to_vec();
                rest.extend_from_slice(&order[i + len..]);
                let mut best_pos = None;
                for pos in 0..=rest.len() {
                    if pos == i {
                        continue;
                    }
                    let mut cand = rest[..pos].to_vec();
                    cand.extend_from_slice(&block);
                    cand.extend_from_slice(&rest[pos..]);
                    let s = path_score(&cand, w);
                    if s > best + 1e-9 {
                        best = s;
                        best_pos = Some(cand);
                    }
                }
                if let Some(c) = best_pos {
                    order = c;
                    improved = true;
                }
                i += 1;
            }
        }
    }
    order
}

/// Heuristic solver: best of greedy starts from every node, each refined by local search.
pub fn heuristic_order(w: &[Vec<f64>]) -> Vec<usize> {
    let n = w.len();
    let starts: Vec<usize> = if n <= 60 { (0..n).collect() } else { (0..n).step_by(n / 30).collect() };
    let mut best: Option<(f64, Vec<usize>)> = None;
    for s in starts {
        let order = local_search(greedy_from(s, w), w);
        let score = path_score(&order, w);
        if best.as_ref().is_none_or(|b| score > b.0 + 1e-9) {
            best = Some((score, order));
        }
    }
    best.map(|b| b.1).unwrap_or_default()
}

/// Reorder tracks for maximum harmonic/tempo flow. Returns a permutation of `0..tracks.len()`.
pub fn smart_reorder(tracks: &[ReorderTrack]) -> Vec<usize> {
    let n = tracks.len();
    if n <= 2 {
        if n == 2 {
            let w = score_matrix(tracks);
            return if w[1][0] > w[0][1] + 1e-9 { vec![1, 0] } else { vec![0, 1] };
        }
        return (0..n).collect();
    }
    let w = score_matrix(tracks);
    let order = if n <= 12 { held_karp(&w) } else { heuristic_order(&w) };
    // Prefer the original order on ties so repeated presses are stable.
    let original: Vec<usize> = (0..n).collect();
    if path_score(&original, &w) >= path_score(&order, &w) - 1e-9 {
        original
    } else {
        order
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(c: &str, bpm: f64) -> ReorderTrack {
        ReorderTrack { camelot: c.into(), bpm }
    }

    #[test]
    fn camelot_scores_follow_the_wheel() {
        assert_eq!(camelot_score("3B", "3B"), 100.0);
        assert_eq!(camelot_score("3B", "2B"), 90.0);
        assert_eq!(camelot_score("3B", "4B"), 90.0);
        assert_eq!(camelot_score("12A", "1A"), 90.0); // wraps around
        assert_eq!(camelot_score("3B", "3A"), 85.0);
        assert_eq!(camelot_score("3B", "5B"), 70.0);
        assert!(camelot_score("3B", "9B") <= 20.0);
        assert!(camelot_score("3B", "8A") <= 20.0);
        assert_eq!(camelot_score("??", "3B"), 50.0);
        assert_eq!(parse_camelot("11a"), Some((11, true)));
        assert_eq!(parse_camelot("13B"), None);
    }

    #[test]
    fn tempo_scores_handle_half_and_double_time() {
        assert_eq!(tempo_score(128.0, 131.5), 100.0);
        assert_eq!(tempo_score(78.0, 156.0), 100.0);
        assert_eq!(tempo_score(156.0, 79.0), 100.0);
        let s5 = tempo_score(120.0, 125.0);
        assert!(s5 < 100.0 && s5 > 80.0);
        assert!(tempo_score(120.0, 126.0) >= tempo_score(120.0, 130.0));
        assert!(tempo_score(120.0, 140.0) < 30.0);
        // Monotone non-increasing in distance.
        let mut last = 101.0;
        for d in 0..40 {
            let s = tempo_score(120.0, 120.0 + d as f64 * 0.5);
            assert!(s <= last + 1e-9);
            last = s;
        }
    }

    #[test]
    fn exact_solver_matches_brute_force() {
        let tracks = vec![
            t("8A", 124.0),
            t("3B", 128.0),
            t("9A", 126.0),
            t("4B", 130.0),
            t("8B", 122.0),
            t("2B", 127.0),
            t("10A", 125.0),
        ];
        let w = score_matrix(&tracks);
        let order = held_karp(&w);
        let best = path_score(&order, &w);
        // Brute force all permutations of 7.
        fn permute(k: usize, a: &mut Vec<usize>, w: &[Vec<f64>], best: &mut f64) {
            if k == a.len() {
                *best = best.max(path_score(a, w));
                return;
            }
            for i in k..a.len() {
                a.swap(k, i);
                permute(k + 1, a, w, best);
                a.swap(k, i);
            }
        }
        let mut brute = f64::MIN;
        permute(0, &mut (0..7).collect(), &w, &mut brute);
        assert!((best - brute).abs() < 1e-9, "held-karp {best} vs brute {brute}");
    }

    #[test]
    fn reorder_builds_harmonic_chain() {
        // A walk around the wheel shuffled: optimal path visits neighbours in sequence.
        let keys = ["1A", "2A", "3A", "4A", "5A", "6A", "7A", "8A"];
        let shuffled = [5, 0, 7, 2, 6, 1, 4, 3];
        let tracks: Vec<ReorderTrack> = shuffled.iter().map(|&i| t(keys[i], 124.0)).collect();
        let order = smart_reorder(&tracks);
        let seq: Vec<&str> = order.iter().map(|&i| tracks[i].camelot.as_str()).collect();
        for pair in seq.windows(2) {
            assert_eq!(camelot_score(pair[0], pair[1]), 90.0, "sequence {seq:?}");
        }
    }

    #[test]
    fn local_search_improves_greedy_on_large_sets() {
        let mut tracks = Vec::new();
        let mut seed: u64 = 42;
        for _ in 0..40 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let n = (seed >> 33) % 12 + 1;
            let m = (seed >> 20) & 1 == 1;
            let bpm = 100.0 + ((seed >> 40) % 50) as f64;
            tracks.push(t(&format!("{}{}", n, if m { 'A' } else { 'B' }), bpm));
        }
        let w = score_matrix(&tracks);
        let greedy = greedy_from(0, &w);
        let refined = local_search(greedy.clone(), &w);
        assert!(path_score(&refined, &w) >= path_score(&greedy, &w));
        let order = smart_reorder(&tracks);
        let mut sorted = order.clone();
        sorted.sort();
        assert_eq!(sorted, (0..40).collect::<Vec<_>>());
        let original: Vec<usize> = (0..40).collect();
        assert!(path_score(&order, &w) > path_score(&original, &w));
    }
}
