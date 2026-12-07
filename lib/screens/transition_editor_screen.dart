import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/mix_models.dart';
import '../src/rust/api.dart' as djx;
import '../state/djx_controller.dart';
import '../theme/djx_theme.dart';
import '../theme/glass.dart';
import '../widgets/automation_curve_layer.dart';
import '../widgets/cover_art.dart';
import '../widgets/mix_out_overview.dart';
import '../widgets/preset_selector_bar.dart';
import '../widgets/stacked_waveform_painter.dart';
import '../widgets/transition_badge.dart';

/// Track-to-track transition editor: stacked 3-band waveforms on a shared beat grid, automation
/// curves, live audition loop and presets.
class TransitionEditorScreen extends StatefulWidget {
  const TransitionEditorScreen({super.key, required this.controller, required this.playlistId, required this.index});

  final DjxController controller;
  final int playlistId;
  final int index;

  @override
  State<TransitionEditorScreen> createState() => _TransitionEditorScreenState();
}

class _TransitionEditorScreenState extends State<TransitionEditorScreen> with SingleTickerProviderStateMixin {
  djx.TransitionView? _view;
  String? _error;
  TransitionDraft? _draft;
  TransitionDraft? _lastCustom;
  int _revision = 0;
  djx.WaveformData? _outWave;
  djx.WaveformData? _inWave;

  CurveFocus _focus = CurveFocus.all;
  bool _snap = true;
  bool _stepMode = false;
  bool _fine = false;

  Timer? _saveTimer;
  bool _dirty = false;

  final ValueNotifier<double> _playheadBeat = ValueNotifier(0);
  double _cursorProgress = 0;
  late final Ticker _ticker;

  /// Set between pressing play and the engine confirming, so the pill reacts instantly.
  bool _starting = false;

  /// Mix-out being dragged / just placed, until the next view from Rust arrives.
  int? _liveCue;

  /// Transient "8 bars" read-out while pinching.
  final ValueNotifier<String?> _barsHud = ValueNotifier(null);
  Timer? _hudTimer;

  DjxController get _c => widget.controller;

  @override
  void initState() {
    super.initState();
    _ticker = createTicker(_onTick)..start();
    _load();
  }

  @override
  void dispose() {
    _ticker.dispose();
    _saveTimer?.cancel();
    _hudTimer?.cancel();
    _barsHud.dispose();
    if (_dirty && _draft != null) {
      unawaited(
        djx
            .saveTransition(playlistId: widget.playlistId, index: widget.index, spec: _draft!.toSpec())
            .then((_) => _c.refreshDetail(), onError: (Object _) {}),
      );
    }
    if (_auditioningThis) _c.stopPlayback();
    _playheadBeat.dispose();
    super.dispose();
  }

  Future<void> _load() async {
    try {
      final view = await djx.getTransition(playlistId: widget.playlistId, index: widget.index);
      final draft = TransitionDraft.fromSpec(view.spec);
      if (!mounted) return;
      setState(() {
        _view = view;
        _draft = draft;
        if (draft.preset == djx.TransitionPreset.custom) _lastCustom = draft.copy();
      });
      final waves = await Future.wait([_c.waveform(view.fromTrack.id), _c.waveform(view.toTrack.id)]);
      if (!mounted) return;
      setState(() {
        _outWave = waves[0];
        _inWave = waves[1];
      });
    } catch (e) {
      if (mounted) setState(() => _error = '$e');
    }
  }

  // ------------------------------------------------------------------------------- playback

  bool get _auditioningThis {
    final s = _c.playback.value;
    return s != null &&
        s.mode == djx.PlaybackMode.audition &&
        s.playlistId == widget.playlistId &&
        s.transitionIndex == widget.index;
  }

  void _onTick(Duration elapsed) {
    final draft = _draft;
    final view = _view;
    if (draft == null || view == null) return;
    var progress = _cursorProgress;
    if (_auditioningThis) {
      final clock = _c.clock;
      clock.overlapRate = view.overlapSecs > 0 ? 1 / view.overlapSecs : 0;
      progress = clock.overlapProgress;
      _cursorProgress = progress;
      if (_starting && (_c.playback.value?.playing ?? false)) setState(() => _starting = false);
    }
    final beat = progress * draft.beats;
    if ((beat - _playheadBeat.value).abs() > 1e-6) _playheadBeat.value = beat;
  }

  Future<void> _togglePlay() async {
    final draft = _draft;
    if (draft == null) return;
    final s = _c.playback.value;
    if (_auditioningThis && s != null) {
      if (s.playing) {
        _c.pause();
      } else {
        _c.play();
      }
      return;
    }
    setState(() => _starting = true);
    try {
      await djx.auditionTransition(
        playlistId: widget.playlistId,
        index: widget.index,
        spec: draft.toSpec(),
        startProgress: _cursorProgress,
      );
      _c.clock.jump(overlapProgress: _cursorProgress);
    } catch (e) {
      if (mounted) setState(() => _starting = false);
      _c.toast('$e');
    }
    // Never leave the pill stuck if the engine cannot start.
    Future<void>.delayed(const Duration(seconds: 4), () {
      if (mounted && _starting) setState(() => _starting = false);
    });
  }

  void _seek(double beat) {
    final draft = _draft;
    if (draft == null) return;
    final progress = (beat / draft.beats).clamp(0.0, 0.999);
    _cursorProgress = progress;
    _playheadBeat.value = progress * draft.beats;
    if (_auditioningThis) {
      _c.clock.jump(overlapProgress: progress);
      try {
        djx.playbackSeekProgress(progress: progress);
      } catch (e) {
        _c.toast('$e');
      }
    }
  }

  // --------------------------------------------------------------------------------- editing

  void _changed({bool persist = true, bool geometry = false}) {
    final draft = _draft;
    if (draft == null) return;
    setState(() => _revision++);
    if (draft.preset == djx.TransitionPreset.custom) _lastCustom = draft.copy();
    if (_auditioningThis) {
      try {
        djx.updateAudition(spec: draft.toSpec());
      } catch (e) {
        _c.toast('$e');
      }
    }
    if (persist) _scheduleSave();
    if (geometry) unawaited(_refreshGeometry());
  }

  void _scheduleSave() {
    _dirty = true;
    _saveTimer?.cancel();
    _saveTimer = Timer(const Duration(milliseconds: 400), _save);
  }

  Future<void> _save() async {
    final draft = _draft;
    if (!_dirty || draft == null) return;
    _dirty = false;
    try {
      final v = await djx.saveTransition(playlistId: widget.playlistId, index: widget.index, spec: draft.toSpec());
      if (mounted) {
        setState(() {
          _view = v;
          _liveCue = null;
        });
      }
    } catch (e) {
      _c.toast('Could not save transition: $e');
    }
  }

  Future<void> _refreshGeometry() async {
    final draft = _draft;
    if (draft == null) return;
    try {
      final v = await djx.previewTransition(playlistId: widget.playlistId, index: widget.index, spec: draft.toSpec());
      if (mounted) {
        setState(() {
          _view = v;
          _liveCue = null;
        });
      }
    } catch (e) {
      _c.toast('$e');
    }
  }

  /// Outgoing cue beat on screen (follows a drag at once, before Rust has answered).
  int _cueBeat(djx.TransitionView v) => _liveCue ?? v.outCueBeat;

  /// Outgoing source time at master beat 0.
  double _outCueSecs(djx.TransitionView v) => v.outFirstBeat + _cueBeat(v) * v.outBeatPeriod;

  /// Place the mix-out by hand (`null` hands it back to Auto). Auto/Fade/Rise curves are rebuilt
  /// for the new spot.
  void _setOutCue(int? beat) {
    final draft = _draft;
    final view = _view;
    if (draft == null || view == null) return;
    draft.outCueBeat = beat;
    setState(() => _liveCue = beat ?? view.autoOutCueBeat);
    if (draft.preset != djx.TransitionPreset.custom) {
      try {
        draft.applySpec(
          djx.buildPreset(
            playlistId: widget.playlistId,
            index: widget.index,
            preset: draft.preset,
            bars: draft.bars,
            incomingOffsetBeats: draft.offsetBeats,
            outCueBeat: beat,
          ),
        );
      } catch (e) {
        _c.toast('$e');
      }
    }
    _changed(geometry: true);
  }

  /// Incoming source time at master beat 0 for a slip offset (local, so dragging is instant).
  double _inCue(djx.TransitionView v, int offset) =>
      v.inCueSecs + (v.spec.incomingOffsetBeats - offset) * v.inBeatPeriod;

  void _onSlip(int offset) {
    final draft = _draft;
    if (draft == null) return;
    draft.offsetBeats = offset;
    draft.preset = djx.TransitionPreset.custom;
    _changed(persist: false);
  }

  void _setBars(int bars) {
    final draft = _draft;
    if (draft == null || bars == draft.bars) return;
    draft.bars = bars;
    if (draft.preset != djx.TransitionPreset.custom) {
      try {
        draft.applySpec(
          djx.buildPreset(
            playlistId: widget.playlistId,
            index: widget.index,
            preset: draft.preset,
            bars: bars,
            incomingOffsetBeats: draft.offsetBeats,
            outCueBeat: draft.outCueBeat,
          ),
        );
      } catch (e) {
        _c.toast('$e');
      }
    }
    _changed(geometry: true);
  }

  /// One pinch level: `+1` = next longer length in [kAllowedBars], `-1` = next shorter.
  void _zoomBars(int direction) {
    final draft = _draft;
    if (draft == null) return;
    // Saved transitions may hold a length between levels; step from the nearest one.
    var i = 0;
    for (var k = 1; k < kAllowedBars.length; k++) {
      if ((kAllowedBars[k] - draft.bars).abs() < (kAllowedBars[i] - draft.bars).abs()) i = k;
    }
    final next = kAllowedBars[(i + direction).clamp(0, kAllowedBars.length - 1)];
    if (next == draft.bars) {
      HapticFeedback.lightImpact();
      _flashBars(direction > 0 ? '$next bars · longest' : '$next bars · shortest');
      return;
    }
    HapticFeedback.selectionClick();
    _setBars(next);
    _flashBars('$next bars');
  }

  void _flashBars(String text) {
    _barsHud.value = text;
    _hudTimer?.cancel();
    _hudTimer = Timer(const Duration(milliseconds: 900), () => _barsHud.value = null);
  }

  void _selectPreset(djx.TransitionPreset preset) {
    final draft = _draft;
    if (draft == null) return;
    if (preset == djx.TransitionPreset.custom) {
      final custom = _lastCustom;
      if (custom == null || draft.preset == djx.TransitionPreset.custom) return;
      final barsChanged = custom.bars != draft.bars;
      setState(() => _draft = custom.copy());
      _changed(geometry: barsChanged);
      return;
    }
    try {
      draft.applySpec(
        djx.buildPreset(
          playlistId: widget.playlistId,
          index: widget.index,
          preset: preset,
          bars: draft.bars,
          incomingOffsetBeats: draft.offsetBeats,
          outCueBeat: draft.outCueBeat,
        ),
      );
      _changed();
    } catch (e) {
      _c.toast('$e');
    }
  }

  Future<void> _reset() async {
    try {
      final v = await djx.resetTransition(playlistId: widget.playlistId, index: widget.index);
      if (!mounted) return;
      _saveTimer?.cancel();
      _dirty = false;
      setState(() {
        _view = v;
        _draft = TransitionDraft.fromSpec(v.spec);
        _lastCustom = null;
        _revision++;
      });
      if (_auditioningThis) djx.updateAudition(spec: v.spec);
    } catch (e) {
      _c.toast('$e');
    }
  }

  // ----------------------------------------------------------------------------------- build

  @override
  Widget build(BuildContext context) {
    final view = _view;
    final draft = _draft;
    Widget body;
    if (_error != null) {
      body = _ErrorState(message: _error!, onBack: () => Navigator.of(context).maybePop());
    } else if (view == null || draft == null) {
      body = const Center(child: CircularProgressIndicator());
    } else {
      body = _buildEditor(context, view, draft);
    }
    final from = view?.fromTrack;
    return Scaffold(
      backgroundColor: DjxColors.background,
      body: ArtworkTintBuilder(
        path: from?.coverPath,
        seed: from?.title,
        builder: (context, tint) => AmbientBackground(
          tint: tint,
          child: BackdropGroup(
            child: SafeArea(
              child: CallbackShortcuts(
                bindings: {
                  const SingleActivator(LogicalKeyboardKey.space): _togglePlay,
                  const SingleActivator(LogicalKeyboardKey.escape): () => Navigator.of(context).maybePop(),
                },
                child: Focus(autofocus: true, child: body),
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildEditor(BuildContext context, djx.TransitionView view, TransitionDraft draft) {
    final compact = MediaQuery.sizeOf(context).width < 600;
    final viewport = EditorViewport.forOverlap(draft.beats, fine: _fine);
    return Padding(
      padding: EdgeInsets.fromLTRB(compact ? 10 : 20, 8, compact ? 10 : 20, compact ? 10 : 18),
      child: Column(
        children: [
          _Header(
            track: view.fromTrack,
            cueSecs: _outCueSecs(view),
            fine: _fine,
            onBack: () => Navigator.of(context).maybePop(),
            onToggleFine: () => setState(() => _fine = !_fine),
          ),
          const SizedBox(height: 10),
          _Toolbar(
            focus: _focus,
            snap: _snap,
            stepMode: _stepMode,
            view: view,
            offsetBeats: draft.offsetBeats,
            onFocus: (f) => setState(() => _focus = f),
            onSnap: () => setState(() => _snap = !_snap),
            onStepMode: () => setState(() => _stepMode = !_stepMode),
            onReset: _reset,
          ),
          const SizedBox(height: 10),
          MixOutOverview(
            wave: _outWave,
            duration: view.fromTrack.durationSecs,
            grid: MixOutGrid.of(view),
            cueBeat: _cueBeat(view),
            autoBeat: view.autoOutCueBeat,
            fixed: draft.outCueBeat != null,
            overlapBeats: draft.beats,
            snapToPhrases: _snap,
            onChanged: (b) => setState(() => _liveCue = b),
            onCommit: _setOutCue,
            onAuto: () => _setOutCue(null),
          ),
          const SizedBox(height: 10),
          Expanded(
            child: Glass(
              weight: GlassWeight.thick,
              borderRadius: const BorderRadius.all(Radius.circular(22)),
              child: LayoutBuilder(
                builder: (context, constraints) {
                  final layout = StageLayout(constraints.biggest);
                  return Stack(
                    children: [
                      Positioned.fill(
                        child: RepaintBoundary(
                          child: CustomPaint(
                            painter: StackedWaveformPainter(
                              viewport: viewport,
                              beats: draft.beats,
                              outgoing: WaveformLane(
                                data: _outWave,
                                cueSecs: _outCueSecs(view),
                                secsPerBeat: view.outBeatPeriod,
                              ),
                              incoming: WaveformLane(
                                data: _inWave,
                                cueSecs: _inCue(view, draft.offsetBeats),
                                secsPerBeat: view.inBeatPeriod,
                              ),
                            ),
                          ),
                        ),
                      ),
                      Positioned.fill(
                        child: AutomationCurveLayer(
                          draft: draft,
                          revision: _revision,
                          viewport: viewport,
                          focus: _focus,
                          snapToGrid: _snap,
                          stepMode: _stepMode,
                          fineMode: _fine,
                          onCurvesChanged: () => _changed(persist: false),
                          onCurvesCommitted: _scheduleSave,
                          onSeek: _seek,
                          onSlip: _onSlip,
                          onSlipEnd: _scheduleSave,
                          onZoomStep: _zoomBars,
                        ),
                      ),
                      Positioned.fill(
                        child: IgnorePointer(
                          child: RepaintBoundary(
                            child: CustomPaint(
                              painter: PlayheadPainter(beat: _playheadBeat, viewport: viewport),
                            ),
                          ),
                        ),
                      ),
                      if (_outWave == null || _inWave == null)
                        const Positioned(
                          top: 8,
                          right: 12,
                          child: SizedBox.square(dimension: 14, child: CircularProgressIndicator(strokeWidth: 2)),
                        ),
                      Positioned(
                        left: 0,
                        right: 0,
                        top: layout.gapCenterY - 20,
                        child: Center(
                          child: ValueListenableBuilder<djx.PlaybackState?>(
                            valueListenable: _c.playback,
                            builder: (context, s, _) => _PlayPill(
                              playing: _starting || (_auditioningThis && (s?.playing ?? false)),
                              buffering: _starting || (_auditioningThis && (s?.buffering ?? false)),
                              onTap: _togglePlay,
                            ),
                          ),
                        ),
                      ),
                      Positioned(
                        left: 0,
                        right: 0,
                        bottom: 10,
                        child: Center(
                          child: _BarsPill(bars: draft.bars, onSelected: _setBars),
                        ),
                      ),
                      Positioned(
                        left: 0,
                        right: 0,
                        top: 12,
                        child: IgnorePointer(
                          child: Center(child: _BarsHud(text: _barsHud)),
                        ),
                      ),
                    ],
                  );
                },
              ),
            ),
          ),
          const SizedBox(height: 12),
          _TrackRow(track: view.toTrack, trailing: formatClock(view.toTrack.durationSecs)),
          const SizedBox(height: 16),
          PresetSelectorBar(selected: draft.preset, customAvailable: _lastCustom != null, onSelected: _selectPreset),
        ],
      ),
    );
  }
}

class _Header extends StatelessWidget {
  const _Header({
    required this.track,
    required this.cueSecs,
    required this.fine,
    required this.onBack,
    required this.onToggleFine,
  });

  final djx.TrackInfo track;
  final double cueSecs;
  final bool fine;
  final VoidCallback onBack;
  final VoidCallback onToggleFine;

  @override
  Widget build(BuildContext context) {
    return Row(
      children: [
        IconButton(onPressed: onBack, icon: const Icon(Icons.arrow_back_rounded), tooltip: 'Back'),
        const SizedBox(width: 4),
        Expanded(
          child: _TrackRow(track: track, trailing: formatClock(cueSecs), trailingTooltip: 'Transition cue'),
        ),
        const SizedBox(width: 6),
        Tooltip(
          message: fine ? 'Exit fine zoom / node insertion' : 'Fine beat zoom + tap to insert nodes',
          child: Material(
            color: fine ? DjxColors.accent : DjxColors.glassFill,
            shape: CircleBorder(side: BorderSide(color: fine ? DjxColors.accent : DjxColors.glassEdge)),
            clipBehavior: Clip.antiAlias,
            child: InkWell(
              onTap: onToggleFine,
              child: SizedBox.square(
                dimension: 36,
                child: Icon(Icons.add_rounded, color: fine ? DjxColors.background : DjxColors.textPrimary),
              ),
            ),
          ),
        ),
      ],
    );
  }
}

/// Cover, title/artist, BPM, Camelot badge and a time on the right.
class _TrackRow extends StatelessWidget {
  const _TrackRow({required this.track, required this.trailing, this.trailingTooltip});
  final djx.TrackInfo track;
  final String trailing;
  final String? trailingTooltip;

  @override
  Widget build(BuildContext context) {
    final time = Text(trailing, style: DjxText.meta.copyWith(color: DjxColors.textPrimary));
    return Row(
      children: [
        CoverArt(path: track.coverPath, size: 44, seed: track.title),
        const SizedBox(width: 12),
        Expanded(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Text(track.title, maxLines: 1, overflow: TextOverflow.ellipsis, style: DjxText.title),
              const SizedBox(height: 2),
              Text(
                track.artist.isEmpty ? 'Unknown artist' : track.artist,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: DjxText.subtitle,
              ),
            ],
          ),
        ),
        const SizedBox(width: 10),
        Text(formatBpm(track.bpm), style: DjxText.meta),
        const SizedBox(width: 10),
        CamelotBadge(track.camelot),
        const SizedBox(width: 10),
        trailingTooltip == null ? time : Tooltip(message: trailingTooltip!, child: time),
      ],
    );
  }
}

class _Toolbar extends StatelessWidget {
  const _Toolbar({
    required this.focus,
    required this.snap,
    required this.stepMode,
    required this.view,
    required this.offsetBeats,
    required this.onFocus,
    required this.onSnap,
    required this.onStepMode,
    required this.onReset,
  });

  final CurveFocus focus;
  final bool snap;
  final bool stepMode;
  final djx.TransitionView view;
  final int offsetBeats;
  final ValueChanged<CurveFocus> onFocus;
  final VoidCallback onSnap;
  final VoidCallback onStepMode;
  final VoidCallback onReset;

  @override
  Widget build(BuildContext context) {
    final tempo = view.beatmatched
        ? '${view.bpmStart.toStringAsFixed(1)} → ${view.bpmEnd.toStringAsFixed(1)} bpm'
        : 'Tempo gap too large — no beat-match';
    return SingleChildScrollView(
      scrollDirection: Axis.horizontal,
      child: Row(
        children: [
          for (final f in CurveFocus.values) ...[
            _Chip(
              label: f.label,
              selected: focus == f,
              color: switch (f) {
                CurveFocus.all => DjxColors.textPrimary,
                CurveFocus.volume => DjxColors.volume,
                CurveFocus.eq => DjxColors.eq,
                CurveFocus.fx => DjxColors.fx,
              },
              onTap: () => onFocus(f),
            ),
            const SizedBox(width: 6),
          ],
          const SizedBox(width: 8),
          _Chip(
            label: snap ? 'Snap: beat' : 'Snap: free',
            icon: snap ? Icons.grid_on_rounded : Icons.grid_off_rounded,
            selected: snap,
            onTap: onSnap,
            tooltip: 'Snap nodes to the beat grid',
          ),
          const SizedBox(width: 6),
          _Chip(
            label: stepMode ? 'Tap: step/linear' : 'Tap: add node',
            icon: stepMode ? Icons.stairs_rounded : Icons.show_chart_rounded,
            selected: stepMode,
            onTap: onStepMode,
            tooltip: 'When on, tapping a segment toggles a linear ramp / 90° step',
          ),
          const SizedBox(width: 6),
          _Chip(label: 'Reset', icon: Icons.restart_alt_rounded, selected: false, onTap: onReset),
          const SizedBox(width: 14),
          Text(tempo, style: DjxText.meta),
          if (offsetBeats != 0) ...[
            const SizedBox(width: 12),
            Text('Slip ${offsetBeats > 0 ? '+' : ''}$offsetBeats beats', style: DjxText.meta),
          ],
          if (view.phraseCues) ...[
            const SizedBox(width: 12),
            PhraseStatus(phraseBeats: view.phraseBeats, offsetBeats: offsetBeats),
          ],
          if (view.vocalChecked) ...[
            const SizedBox(width: 12),
            VocalStatus(clashBars: view.vocalClashBars, avoided: view.vocalAvoided),
          ],
          if (view.outroCue) ...[
            const SizedBox(width: 12),
            const Tooltip(
              message:
                  'Auto starts this transition where the outgoing track\'s outro begins, '
                  'so its quiet tail is not played on its own.',
              child: Text('Mixes out at the outro', style: DjxText.meta),
            ),
          ],
        ],
      ),
    );
  }
}

/// Whether the two tracks' vocals (or lead lines) overlap in the blend.
class VocalStatus extends StatelessWidget {
  const VocalStatus({super.key, required this.clashBars, required this.avoided});
  final int clashBars;
  final bool avoided;

  @override
  Widget build(BuildContext context) {
    final clear = clashBars == 0;
    final color = clear ? DjxColors.accent : DjxColors.eq;
    final String label;
    final String tip;
    if (clear) {
      label = avoided ? 'Vocals kept apart' : 'No vocal clash';
      tip = avoided
          ? 'Both tracks sing near this transition, so Auto moved the cue points to keep the voices apart.'
          : 'The two tracks do not sing over each other in this blend.';
    } else {
      label = 'Vocals overlap $clashBars bar${clashBars == 1 ? '' : 's'}';
      tip =
          'Both tracks sing during the blend. Auto keeps the overlap short around the swap; move the '
          'mix-out (above the waveforms) to a part without vocals to avoid it.';
    }
    return Tooltip(
      message: tip,
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(clear ? Icons.record_voice_over_rounded : Icons.voice_over_off_rounded, size: 14, color: color),
          const SizedBox(width: 5),
          Text(
            label,
            style: DjxText.meta.copyWith(color: color, fontWeight: FontWeight.w700),
          ),
        ],
      ),
    );
  }
}

/// "Phrase-aligned" while the incoming slip keeps both tracks' phrase lines together, else how
/// far the slip has pushed them apart.
class PhraseStatus extends StatelessWidget {
  const PhraseStatus({super.key, required this.phraseBeats, required this.offsetBeats});
  final int phraseBeats;
  final int offsetBeats;

  @override
  Widget build(BuildContext context) {
    final off = offsetBeats % phraseBeats; // Dart's % is non-negative for a positive divisor.
    final aligned = off == 0;
    final bars = phraseBeats ~/ 4;
    final shift = off <= phraseBeats ~/ 2 ? off : off - phraseBeats;
    final color = aligned ? DjxColors.accent : DjxColors.eq;
    return Tooltip(
      message: aligned
          ? 'Both tracks\' $bars-bar phrases line up: the blend starts on a phrase line of each track.'
          : 'The slip moves the incoming phrases ${shift.abs()} beat${shift.abs() == 1 ? '' : 's'} '
                '${shift > 0 ? 'late' : 'early'}; slip by $phraseBeats beats or reset to line them up again.',
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(aligned ? Icons.view_week_rounded : Icons.warning_amber_rounded, size: 14, color: color),
          const SizedBox(width: 5),
          Text(
            aligned ? 'Phrase-aligned' : 'Off phrase by ${shift.abs()} beat${shift.abs() == 1 ? '' : 's'}',
            style: DjxText.meta.copyWith(color: color, fontWeight: FontWeight.w700),
          ),
        ],
      ),
    );
  }
}

class _Chip extends StatelessWidget {
  const _Chip({
    required this.label,
    required this.selected,
    required this.onTap,
    this.color = DjxColors.textPrimary,
    this.icon,
    this.tooltip,
  });

  final String label;
  final bool selected;
  final VoidCallback onTap;
  final Color color;
  final IconData? icon;
  final String? tooltip;

  @override
  Widget build(BuildContext context) {
    final chip = Material(
      color: selected ? color.withValues(alpha: 0.16) : DjxColors.glassFill,
      shape: StadiumBorder(side: BorderSide(color: selected ? color.withValues(alpha: 0.8) : DjxColors.glassEdge)),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (icon != null) ...[
                Icon(icon, size: 14, color: selected ? color : DjxColors.textSecondary),
                const SizedBox(width: 6),
              ],
              Text(
                label,
                style: TextStyle(
                  color: selected ? color : DjxColors.textSecondary,
                  fontSize: 12,
                  fontWeight: FontWeight.w700,
                ),
              ),
            ],
          ),
        ),
      ),
    );
    final pressable = Pressable(child: chip);
    return tooltip == null ? pressable : Tooltip(message: tooltip!, child: pressable);
  }
}

/// Floating dark pill with a white stop/play glyph between the two waveforms.
class _PlayPill extends StatelessWidget {
  const _PlayPill({required this.playing, required this.buffering, required this.onTap});
  final bool playing;
  final bool buffering;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final Widget glyph;
    if (buffering) {
      glyph = const SizedBox.square(
        key: ValueKey('buffering'),
        dimension: 16,
        child: CircularProgressIndicator(strokeWidth: 2),
      );
    } else if (playing) {
      glyph = Container(
        key: const ValueKey('stop'),
        width: 13,
        height: 13,
        decoration: BoxDecoration(color: DjxColors.textPrimary, borderRadius: BorderRadius.circular(2)),
      );
    } else {
      glyph = const Icon(Icons.play_arrow_rounded, key: ValueKey('play'), color: DjxColors.textPrimary, size: 26);
    }
    return Semantics(
      button: true,
      label: playing ? 'Stop audition' : 'Play transition',
      child: Material(
        // Sits on the glass stage: a vibrant fill, not a second layer of glass.
        color: const Color(0x29FFFFFF),
        shape: const StadiumBorder(side: BorderSide(color: Color(0x33FFFFFF))),
        elevation: 6,
        shadowColor: Colors.black,
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: onTap,
          child: SizedBox(
            width: 64,
            height: 40,
            child: Center(
              child: AnimatedSwitcher(
                duration: const Duration(milliseconds: 140),
                switchInCurve: Curves.easeOutCubic,
                switchOutCurve: Curves.easeInCubic,
                transitionBuilder: (child, anim) => FadeTransition(
                  opacity: anim,
                  child: ScaleTransition(scale: Tween(begin: 0.7, end: 1.0).animate(anim), child: child),
                ),
                child: glyph,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Centered read-out of the overlap length while pinching; materializes (fade + scale) in and
/// out, or just fades when reduced motion is on.
class _BarsHud extends StatelessWidget {
  const _BarsHud({required this.text});
  final ValueListenable<String?> text;

  @override
  Widget build(BuildContext context) {
    final reduce = MediaQuery.disableAnimationsOf(context);
    return ValueListenableBuilder<String?>(
      valueListenable: text,
      builder: (context, value, _) {
        final shown = value != null;
        return AnimatedOpacity(
          opacity: shown ? 1 : 0,
          duration: Duration(milliseconds: shown ? 90 : 260),
          curve: Curves.easeOut,
          child: AnimatedScale(
            scale: shown || reduce ? 1 : 0.92,
            duration: const Duration(milliseconds: 220),
            curve: Curves.easeOutCubic,
            child: GlassPill(
              key: const ValueKey('bars-hud'),
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  const Icon(Icons.pinch_rounded, size: 16, color: DjxColors.textPrimary),
                  const SizedBox(width: 8),
                  Text(value ?? '', style: DjxText.vibrant(14)),
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}

/// "8 bars ▾" overlap-length selector.
class _BarsPill extends StatelessWidget {
  const _BarsPill({required this.bars, required this.onSelected});
  final int bars;
  final ValueChanged<int> onSelected;

  @override
  Widget build(BuildContext context) {
    return PopupMenuButton<int>(
      tooltip: 'Overlap length (pinch the waveforms to change)',
      initialValue: bars,
      onSelected: onSelected,
      position: PopupMenuPosition.over,
      itemBuilder: (_) => [
        for (final b in kAllowedBars)
          PopupMenuItem(
            value: b,
            child: Text(
              '$b bars',
              style: TextStyle(
                color: b == bars ? DjxColors.accent : DjxColors.textPrimary,
                fontWeight: b == bars ? FontWeight.w700 : FontWeight.w500,
              ),
            ),
          ),
      ],
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 7),
        decoration: const ShapeDecoration(
          color: Color(0x29FFFFFF),
          shape: StadiumBorder(side: BorderSide(color: Color(0x33FFFFFF))),
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Text(
              '$bars bars',
              style: const TextStyle(color: DjxColors.textPrimary, fontSize: 13, fontWeight: FontWeight.w700),
            ),
            const SizedBox(width: 4),
            const Icon(Icons.arrow_drop_down_rounded, size: 18, color: DjxColors.textPrimary),
          ],
        ),
      ),
    );
  }
}

class _ErrorState extends StatelessWidget {
  const _ErrorState({required this.message, required this.onBack});
  final String message;
  final VoidCallback onBack;

  @override
  Widget build(BuildContext context) {
    return Center(
      child: Padding(
        padding: const EdgeInsets.all(24),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(Icons.error_outline_rounded, color: DjxColors.danger, size: 36),
            const SizedBox(height: 12),
            Text(message, textAlign: TextAlign.center, style: DjxText.subtitle),
            const SizedBox(height: 16),
            FilledButton(onPressed: onBack, child: const Text('Back')),
          ],
        ),
      ),
    );
  }
}
