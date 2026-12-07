# DJX

Offline DJ playlist & transition mixer. Pick local audio files or folders, let DJX analyse
tempo, beat grid, key and 3-band waveforms, then play the playlist as one continuous,
beat-matched mix — and shape every transition in a waveform editor with volume, bass-swap and
filter automation. Everything runs locally: no accounts, no cloud APIs, no telemetry.

- **Rust core (`rust/`, crate `djx_core`)**: decoding, analysis, SQLite library, harmonic
  sequencing, real-time dual-deck engine (cpal), DSP and offline export.
- **Flutter UI (`lib/`)**: a thin 60 FPS `CustomPainter` + gesture layer over the core, connected
  with `flutter_rust_bridge` v2.

![Playlist with Mix on](docs/screenshots/playlist_mix.png)
![Transition editor](docs/screenshots/transition_editor.png)

## Features

- **Import** individual files (multi-select) or whole folders (recursive): MP3, OPUS, FLAC, AAC,
  M4A, WAV, OGG, ALAC, AIFF, WMA (+ CAF, MKA/WebM). Tags and embedded / folder cover art via
  `lofty`, cached as square thumbnails.
- **Analysis** (parallel, `rayon`): spectral-flux onsets → autocorrelation/comb tempo (70–175 BPM)
  → dynamic-programming beat tracker → fitted constant grid + downbeats; chroma + Krumhansl–Kessler
  key → Camelot (1A–12B); 150 peaks/s low (20–250 Hz) / mid (250 Hz–4 kHz) / high (4–20 kHz)
  waveform; gated loudness for level matching.
- **Playlists** with a **Mix** toggle (BPM, Camelot badge and a `4 bars • Auto` transition pill
  between every pair), drag reorder, **Smart Reorder** (Camelot + tempo graph solver: exact
  Held–Karp up to 12 tracks, multi-start greedy + 2-opt + Or-opt beyond) with **Undo**.
- **Transition editor**: stacked mirrored 3-band waveforms on a shared beat/bar grid, Cyan volume /
  Yellow EQ / Pink FX curves (drag, tap-to-insert, double-tap / right-click / long-press to delete,
  linear or 90° step segments, beat snap or free), drag the lower waveform to slip the incoming track
  by whole beats, 2/4/8/16-bar overlap (4 by default; pinch out with two fingers for more bars, pinch
  in for fewer, one level per step; Ctrl + wheel or a trackpad pinch on desktop), presets
  **Custom / ✦ Auto / Fade / Rise**, live looping audition with hot-swapped edits, green playhead,
  tap/drag to scrub. A **mix-out strip** above the waveforms shows the whole outgoing song (with
  its vocals in pink); drag the overlap window to choose where the mix starts. It snaps to phrase
  lines (bar lines with snapping off), and **Auto** hands the choice back.
- **✦ Auto**: per-bar bass/energy profiles (from the analysed waveform) of both tracks across the
  actual overlap decide the bass-swap bar (where the incoming bass enters / outgoing bass leaves,
  on a phrase line), how each side fades (sparse intros come in early, dense outros leave fast),
  and the filters (deeper high-pass for big tempo gaps, low-passed incoming on key clashes). New
  transitions start at 4 bars (2 when a track is too short). Cue points are **phrase-aware**:
  each track's 8-bar phrase grid is found from where its bass and energy change (it need not start
  on the first downbeat), the outgoing track is mixed out at the start of its outro (or the latest
  phrase line that fits), and the incoming track enters on its first phrase line, so both tracks'
  phrases line up. The editor shows "Phrase-aligned" (or how far a slip moved it off) and when Auto
  mixes out at the outro. Silent intros and fade-out tails are skipped. **Vocal check**: analysis
  marks where a voice or lead melody plays (harmonic sound in 200 Hz–4 kHz that keeps moving, as
  opposed to drums or held pads; no trained model). When both songs would sing over each other,
  Auto tries mixing out up to three phrases earlier or bringing the next song in up to two
  phrases later; if they still overlap, the blend is tightened to about two bars around the swap.
  Songs analysed before this feature get their vocal data in the background the first time
  their playlist is opened. Researched next steps: [docs/AUTO_MIX_OPTIONS.md](docs/AUTO_MIX_OPTIONS.md).
- **Glass UI** (`lib/theme/glass.dart`): content scrolls under a translucent top bar, a floating
  sidebar panel and a floating now-playing card; material weight encodes hierarchy (heavier glass
  for structure, lighter for controls), with backdrop blur + saturation, top-lit hairline edges, an
  ambient background tinted by the playing track's artwork, press feedback on pointer-down, and
  materialize (slide + scale + fade) for floating bars. High-contrast mode switches glass to solid
  fills; reduced motion turns movement into fades.
- **Smoothness**: every start, pause, resume, seek and buffer underrun is de-clicked with an 8 ms
  gain ramp in the audio callback; the playhead is the audible sample (device latency removed,
  interpolated inside each rendered chunk) and is drawn from a display-rate clock that eases out
  report jitter; play/pause flips instantly in the UI; list scrolling on desktop uses a Lenis-style
  eased wheel (`lib/widgets/smooth_scroll.dart`); Space toggles playback.
- **Engine**: dedicated cpal output (PulseAudio/PipeWire with ALSA fallback on Linux, AAudio on
  Android, WASAPI, CoreAudio) fed by a lock-free `rtrb` ring; per deck
  `WSOLA → low-shelf 200 Hz (0…−36 dB) → high-pass 20 Hz–2.5 kHz → low-pass 20 kHz–300 Hz → gain`,
  master soft-knee look-ahead limiter. Across the overlap the master tempo ramps from the outgoing
  to the incoming BPM (half/double-time aware, ±15 % pitch-locked stretch) so both decks stay on
  one grid.
- **Playlist artwork**: a mosaic of the first 1-4 songs' covers by default (one fills the tile,
  two split it, three are one large + two small, four make a grid); click it to choose any image
  or go back to the mosaic. Exports embed it.
- **Trimming**: each playlist entry can play just part of its song (bar-snapped handles on a
  whole-song waveform, live preview). Mixing, cue points, playback and export all respect it.
- **System media controls**: the Android media notification / lock-screen player (and iOS/macOS
  where supported) with play/pause, previous/next, seek and artwork, via `audio_service`.
- **Export**: the same renderer offline → gapless 24-bit WAV, streaming 24-bit FLAC, MP3 320 kbps
  (LAME, with a gapless LAME header) or Ogg Opus 160 kbps, plus a `.cue`, with optional
  title/artist/album/genre/year/comment tags and the playlist artwork. **Normalise loudness**
  (on by default for MP3/Opus) measures the mix with EBU R128 first, then writes it at −14 LUFS
  without letting the true peak go above −1 dBTP (quiet mixes are only raised as far as their
  peaks allow; nothing is limited). Every export carries the line
  `Created using DJX - https://github.com/jeevansai-k/djx.git` under its comment. MP3 encoding
  uses LAME (LGPL), built from source into the app.

## Layout

```text
djx/
├── rust/src/
│   ├── api.rs            bridge API (types + functions, streams for import/playback/export)
│   ├── decoder.rs        Symphonia + libopus/Ogg + ffmpeg bridge (WMA), polyphase resampler
│   ├── metadata.rs       lofty tags, cover thumbnails
│   ├── analyzer.rs       tempo/beat grid, downbeats, Camelot key, 3-band peaks, loudness
│   ├── db.rs             SQLite (tracks, beats, peaks, playlists, transitions, undo)
│   ├── smart_reorder.rs  Camelot/tempo scoring and path solver
│   ├── dsp_graph.rs      curves, biquads, deck chain, WSOLA, limiter
│   ├── mix.rs            transition geometry, presets, mix plans, shared renderer
│   ├── audio_engine.rs   cpal output, render + loader threads
│   └── exporter.rs       WAV/FLAC/cue offline mixdown
├── lib/
│   ├── main.dart
│   ├── theme/{djx_theme,glass}.dart
│   ├── models/mix_models.dart
│   ├── state/djx_controller.dart
│   ├── screens/{library_playlist_screen,transition_editor_screen}.dart
│   └── widgets/{transition_badge,stacked_waveform_painter,automation_curve_layer,preset_selector_bar,cover_art}.dart
├── rust_builder/         cargokit plugin that builds the Rust crate for each platform
├── test/                 Dart unit + widget tests
└── integration_test/     full-stack tests on a desktop device (+ screenshot capture)
```

## Build

Requirements: Flutter (stable), Rust (stable, via rustup), `cmake`, `clang`, `pkg-config`, and on
Linux the GTK 3 and ALSA development packages:

```bash
sudo apt install libgtk-3-dev libasound2-dev cmake clang ninja-build pkg-config
```

Run the desktop app:

```bash
flutter run -d linux
```

Release bundle:

```bash
flutter build linux --release
```

No `libasound2-dev` and no root? `tool/alsa_link_shim.sh` creates a link-only pkg-config entry for
the installed `libasound.so.2`:

```bash
export PKG_CONFIG_PATH="$(tool/alsa_link_shim.sh)${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
```

**Android** (API 26+, needed for AAudio): open the project in Android Studio or run
`flutter build apk`. cargokit installs the Rust targets and builds the core with the NDK
configured in `android/app/build.gradle.kts`. Android specifics:

- `MainActivity` calls `initNative(applicationContext)` (`rust/src/android.rs`) so cpal's AAudio
  backend can reach `AudioManager` through `ndk-context`.
- The vendored cargokit exports `ANDROID_NDK_ROOT` for CMake-built C code (libopus) and accepts
  `compileSdk` values such as `android-37.0` (both marked "DJX" in `rust_builder/cargokit`).
- Picked files arrive as content URIs and are copied into the app's library folder; folder import
  maps the picked tree to its storage path and asks for the audio-read permission.

**Windows / macOS**: the cargokit scaffolding is included (`rust_builder/windows`,
`rust_builder/macos`); build on the respective OS with `flutter build windows|macos`.

### App icon

The "Twin waveforms" icon is defined once in `tool/generate_icons.py` (outgoing waveform fading
out, incoming building in, green playhead in the centre gap; a simplified variant is used at 48 px
and below). It writes the Android adaptive icon (vector foreground + themed monochrome layer) and
legacy PNGs, the Windows `.ico`, the macOS AppIcon set, the Linux window icon and the in-app logo:

```bash
python3 tool/generate_icons.py   # needs ImageMagick
```

On Linux desktops (Wayland docks take icons from launcher entries), add DJX to the launcher with
`tool/install_linux_desktop_entry.sh release` after `flutter build linux --release`.

### Regenerating the bridge

After changing `rust/src/api.rs`:

```bash
cargo install flutter_rust_bridge_codegen --version 2.13.0
flutter_rust_bridge_codegen generate
```

## Tests

```bash
cd rust && cargo test --release   # unit tests + multi-format integration test
flutter analyze && flutter test   # Dart unit + widget tests
flutter test integration_test/app_flow_test.dart -d linux   # import → analyse → mix → audition → export
flutter test integration_test/app_flow_test.dart -d emulator-5554   # same flow on Android
```

`rust/tests/formats.rs` encodes a synthetic loop with the local `ffmpeg` into every supported
format and checks decode, tempo and key for each (skips formats whose encoder is missing).
`cargo test --release -- --ignored engine_plays` plays a short audition on the default output
device.

## Notes

- Library data (SQLite, cover cache) lives in the platform app-support folder under `djx/`.
- WMA has no Rust decoder; DJX decodes it through a locally installed `ffmpeg` (still offline).
  Without ffmpeg, WMA files import but report a clear analysis error.
- Opus uses libopus (built from source by `audiopus_sys`); mono/stereo streams are supported,
  multichannel (surround) Opus is not.
- Analysis and playback decode whole tracks into memory; very long files (multi-hour sets) need
  proportionally more RAM.
- With **Mix** off, playback and export play the tracks back to back without transitions.
