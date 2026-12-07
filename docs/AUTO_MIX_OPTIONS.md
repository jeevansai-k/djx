# Ways to improve Auto mix

What DJX's Auto does today: beat grid + downbeats, Camelot key score, a bass swap on a downbeat
picked from the energy curve, tempo ramp in the beat domain, 4-bar default overlap (pinch to change).
Below are methods from research and open-source projects, ranked by value for the effort.

| # | Method | What it fixes | Effort | Fits offline/Rust? |
|---|--------|---------------|--------|--------------------|
| 1 | Phrase-aware cue points (done) | Transitions starting mid-phrase | Medium | Yes |
| 2 | Section labels (intro/outro/drop) | Mixing over a drop or a vocal chorus | Medium–high | Model export needed |
| 3 | Learn transition length + EQ curves from real DJ mixes | "Robotic" fades | High | Offline training, ship a small table |
| 4 | Stem-aware transitions | Two vocals or two kick lines clashing | High | Needs a separation model |
| 5 | Vocal-clash check (done) | Vocals overlapping in the blend | Low–medium | Yes |
| 6 | Better beat/downbeat tracker | Drifting grids on live drums, breaks | Medium | Model export needed |
| 7 | Mixxx-style intro/outro sections | Silence and long outros eating the mix | Low | Yes |
| 8 | Learned EQ/fader curves (GAN) | Generic curve shapes | Very high | Research grade |

## 1. Phrase-aware cue points — done
Implemented in `rust/src/phrase.rs` and `mix::out_cue` / `mix::in_start`: per-bar bass and
energy change picks the 8-bar (or 4-bar) phrase grid; the outgoing cue goes to the outro start
or the latest phrase line that fits; the incoming enters on its first phrase line.
`rust/tests/phrases.rs` checks it end to end on analysed audio. Notes from the research:

Dance music moves in 8/16/32-bar phrases. Real DJs start the blend on a phrase boundary of the
outgoing track and land the incoming track's first big change on the next one.
- Kim et al. (ISMIR 2020) aligned 1,557 real mixes to their tracks and measured where DJs put
  cue-out/cue-in points and how long transitions last. Code: mir-aidj/djmix-analysis.
- Zehren et al. detect cue points from rules taken from DJ interviews plus an annotated dataset
  (MZehren/Automix, MZehren/M-DJCUE). CUE-DETR (ETH, ISMIR 2024) treats cue points as object
  detection on the spectrogram (ETH-DISCO/cue-detr).
- In DJX: score every 8-bar boundary by energy change (we already have the energy profile) and
  snap `out_cue`/`in_start` to the best one. Pure Rust, no model.

## 2. Section labels
mir-aidj/all-in-one predicts beats, downbeats, tempo and labelled segments (intro, verse,
chorus, break, outro) in one model. With labels, Auto can always mix outro→intro and never
overlap two choruses. It is PyTorch; using it in DJX means exporting to ONNX and running it
through `ort` in Rust, or a cheaper heuristic version on our own novelty curve.

## 3. Learn from real mixes
The djmix dataset gives per-transition length, tempo change and key change from real DJs.
Fit a small table: "for this BPM gap / key score / genre energy, pros use N bars and swap the bass
at X". Ship the table, not the model. This makes the Auto length smarter than a fixed 4 bars
while keeping 4 as the default the user sets.

## 4. Stem-aware transitions
Mosaikbox (Sowula & Knees, ISMIR 2024) removes clashing stems during the overlap (e.g. drop
incoming vocals until the outgoing vocals end) and reports a clear win in listening tests.
DJ.Studio and Mixxx (GSoC 2024 stems) do the same with Demucs (htdemucs: drums/bass/other/vocals).
In DJX this means an optional offline separation pass at import (large model, slow on phones),
then per-stem curves instead of 3-band EQ. Best done as an opt-in "HQ analysis" setting.

## 5. Vocal-clash check (cheap version of 4) — done
`analyzer::vocal_envelope`: 36 log bands in 200 Hz–4 kHz, a 180 ms median against drum hits,
only peaks above each frame's noise floor, and how much that tonal content moves within half a
second (voices and leads move; pads hold). `mix::choose_cues` picks the outgoing/incoming phrase
lines with the least vocal overlap; `auto_curves_at` tightens the blend when some remains.
Calibrated on synthetic audio (drums 0.04, chord pads 0.13, singing 0.53 on a 0–1 scale);
real-song accuracy still needs checking, and arpeggiated synth leads count as "vocals".

## 6. Better beat tracking
CPJKU "Beat This!" (ISMIR 2024) tracks beats and downbeats accurately without a DBN step and is
~20 M parameters. Could replace our DP tracker for hard material via ONNX; keep ours as fallback.

## 7. Intro/outro sections (Mixxx)
Mixxx 2.3 stores intro and outro as sections and its AutoDJ crossfades over the shorter of
outro and intro, with silence detection for the ends. We already detect content bounds; storing
editable intro/outro ranges per track would make Auto follow the DJ's own markers.

## 8. Learned curves
DJtransGAN (Chen et al., ICASSP 2022) learns EQ and fader curves from real DJ mixes with
differentiable DSP. Interesting for presets, but research code; not worth it before 1–5.

## Sources
- Kim et al., Mix-to-track alignment of real DJ mixes: https://arxiv.org/abs/2008.10267 (code: https://github.com/mir-aidj/djmix-analysis)
- All-in-one structure analyzer: https://github.com/mir-aidj/all-in-one
- Zehren et al., Automatic cue point detection: https://arxiv.org/abs/2007.08411
- CUE-DETR: https://arxiv.org/abs/2407.06823
- Mosaikbox (Sowula & Knees, ISMIR 2024): https://ismir2024program.ismir.net/poster_261.html
- Mixxx intro/outro cues and AutoDJ: https://mixxx.org/news/2020-07-09-intro-outro-sections
- Mixxx stem mixing (GSoC 2024): https://mixxx.org/news/2024-08-26-STEM-Mixing
- DJ.Studio on stems in transitions: https://dj.studio/blog/stem-separation-djs-methods-benchmarks
- Beat This! beat tracker: https://github.com/CPJKU/beat_this
- Vande Veire & De Bie, automatic DJ for Drum and Bass: https://github.com/lenvdv/dnb-autodj-3
- DJtransGAN: https://arxiv.org/abs/2110.06525
