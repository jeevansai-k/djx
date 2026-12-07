import 'package:material_ui/material_ui.dart';

import '../src/rust/api.dart';
import '../theme/djx_theme.dart';

/// The three automation lanes drawn over each waveform.
enum CurveLane { volume, eq, fx }

extension CurveLaneInfo on CurveLane {
  Color get color => switch (this) {
    CurveLane.volume => DjxColors.volume,
    CurveLane.eq => DjxColors.eq,
    CurveLane.fx => DjxColors.fx,
  };

  String get label => switch (this) {
    CurveLane.volume => 'Vol',
    CurveLane.eq => 'EQ',
    CurveLane.fx => 'FX',
  };

  /// Value of the lane when it does nothing: full volume, flat EQ, filter off.
  double get neutral => switch (this) {
    CurveLane.volume => 1.0,
    CurveLane.eq => 1.0,
    CurveLane.fx => 0.5,
  };
}

enum DeckSide { outgoing, incoming }

/// Which curves the editor shows as interactive.
enum CurveFocus { all, volume, eq, fx }

extension CurveFocusInfo on CurveFocus {
  String get label => switch (this) {
    CurveFocus.all => 'All',
    CurveFocus.volume => 'Vol',
    CurveFocus.eq => 'EQ',
    CurveFocus.fx => 'FX',
  };

  bool includes(CurveLane lane) => switch (this) {
    CurveFocus.all => true,
    CurveFocus.volume => lane == CurveLane.volume,
    CurveFocus.eq => lane == CurveLane.eq,
    CurveFocus.fx => lane == CurveLane.fx,
  };
}

const List<int> kAllowedBars = [2, 4, 8, 16];

class PresetOption {
  const PresetOption(this.preset, this.label, this.description);
  final TransitionPreset preset;
  final String label;
  final String description;
}

/// Bottom preset cards, in display order.
const List<PresetOption> kPresetOptions = [
  PresetOption(TransitionPreset.custom, 'Custom', 'Your own curves'),
  PresetOption(TransitionPreset.auto, '✦ Auto', 'Beat-matched blend with bass swap'),
  PresetOption(TransitionPreset.fade, 'Fade', 'Equal-power crossfade'),
  PresetOption(TransitionPreset.rise, 'Rise', 'Filter rise, swap at the drop'),
];

extension TransitionPresetLabel on TransitionPreset {
  String get label => switch (this) {
    TransitionPreset.auto => 'Auto',
    TransitionPreset.fade => 'Fade',
    TransitionPreset.rise => 'Rise',
    TransitionPreset.custom => 'Custom',
  };
}

/// Evaluate a breakpoint curve exactly like the Rust engine (`dsp_graph::eval_curve`).
double evaluateCurve(List<CurveNode> nodes, double x, double fallback) {
  if (nodes.isEmpty) return fallback;
  if (nodes.length == 1 || x <= nodes.first.x) return nodes.first.y.clamp(0.0, 1.0);
  for (var i = 0; i < nodes.length - 1; i++) {
    final a = nodes[i];
    final b = nodes[i + 1];
    if (x < b.x) {
      if (a.step) return a.y.clamp(0.0, 1.0);
      final span = b.x - a.x;
      if (span <= 1e-12) return b.y.clamp(0.0, 1.0);
      final t = (x - a.x) / span;
      return (a.y + (b.y - a.y) * t).clamp(0.0, 1.0);
    }
  }
  return nodes.last.y.clamp(0.0, 1.0);
}

/// Sorted, clamped, spanning 0..1 — the shape the engine expects.
List<CurveNode> normalizeCurve(List<CurveNode> nodes, double neutral) {
  final out = [for (final n in nodes) CurveNode(x: n.x.clamp(0.0, 1.0), y: n.y.clamp(0.0, 1.0), step: n.step)]
    ..sort((a, b) => a.x.compareTo(b.x));
  if (out.isEmpty) {
    return [CurveNode(x: 0, y: neutral, step: false), CurveNode(x: 1, y: neutral, step: false)];
  }
  if (out.first.x > 0) out.insert(0, CurveNode(x: 0, y: out.first.y, step: false));
  if (out.last.x < 1) out.add(CurveNode(x: 1, y: out.last.y, step: false));
  return out;
}

/// Mutable editing model for one transition.
class TransitionDraft {
  TransitionDraft(this._curves, {required this.bars, required this.preset, required this.offsetBeats, this.outCueBeat});

  factory TransitionDraft.fromSpec(TransitionSpec spec) {
    Map<CurveLane, List<CurveNode>> deck(DeckCurves c) => {
      CurveLane.volume: normalizeCurve(c.volume, CurveLane.volume.neutral),
      CurveLane.eq: normalizeCurve(c.eq, CurveLane.eq.neutral),
      CurveLane.fx: normalizeCurve(c.fx, CurveLane.fx.neutral),
    };
    return TransitionDraft(
      {DeckSide.outgoing: deck(spec.outgoing), DeckSide.incoming: deck(spec.incoming)},
      bars: spec.bars,
      preset: spec.preset,
      offsetBeats: spec.incomingOffsetBeats,
      outCueBeat: spec.outCueBeat,
    );
  }

  int bars;
  TransitionPreset preset;
  int offsetBeats;

  /// Hand-placed outgoing cue (beat index in the outgoing track); null lets Auto place it.
  int? outCueBeat;
  final Map<DeckSide, Map<CurveLane, List<CurveNode>>> _curves;

  int get beats => bars * 4;

  List<CurveNode> nodes(DeckSide side, CurveLane lane) => _curves[side]![lane]!;

  void setNodes(DeckSide side, CurveLane lane, List<CurveNode> nodes) {
    _curves[side]![lane] = normalizeCurve(nodes, lane.neutral);
  }

  double valueAt(DeckSide side, CurveLane lane, double x) => evaluateCurve(nodes(side, lane), x, lane.neutral);

  TransitionDraft copy() => TransitionDraft(
    {
      for (final side in DeckSide.values)
        side: {for (final lane in CurveLane.values) lane: List<CurveNode>.of(nodes(side, lane))},
    },
    bars: bars,
    preset: preset,
    offsetBeats: offsetBeats,
    outCueBeat: outCueBeat,
  );

  TransitionSpec toSpec() {
    DeckCurves deck(DeckSide s) => DeckCurves(
      volume: List.of(nodes(s, CurveLane.volume)),
      eq: List.of(nodes(s, CurveLane.eq)),
      fx: List.of(nodes(s, CurveLane.fx)),
    );
    return TransitionSpec(
      bars: bars,
      preset: preset,
      incomingOffsetBeats: offsetBeats,
      outgoing: deck(DeckSide.outgoing),
      incoming: deck(DeckSide.incoming),
      outCueBeat: outCueBeat,
    );
  }

  /// Replace the curves with a preset's (keeps bars/offset from [spec]).
  void applySpec(TransitionSpec spec) {
    final other = TransitionDraft.fromSpec(spec);
    bars = other.bars;
    preset = other.preset;
    offsetBeats = other.offsetBeats;
    outCueBeat = other.outCueBeat;
    for (final side in DeckSide.values) {
      for (final lane in CurveLane.values) {
        _curves[side]![lane] = other.nodes(side, lane);
      }
    }
  }

  /// Insert a node on the curve at [x] (keeping the curve's current value there).
  /// Returns the new node's index.
  int insertNode(DeckSide side, CurveLane lane, double x, {double? y}) {
    final list = nodes(side, lane);
    final cx = x.clamp(0.0, 1.0);
    final value = y ?? evaluateCurve(list, cx, lane.neutral);
    var index = list.indexWhere((n) => n.x > cx);
    if (index < 0) index = list.length;
    // A node inserted inside a step segment inherits the step so the shape is unchanged.
    final inheritStep = index > 0 && list[index - 1].step;
    list.insert(index, CurveNode(x: cx, y: value.clamp(0.0, 1.0), step: inheritStep));
    preset = TransitionPreset.custom;
    return index;
  }

  /// Move node [index]; end points keep x = 0 / 1, interior nodes stay between neighbours.
  void moveNode(DeckSide side, CurveLane lane, int index, double x, double y) {
    final list = nodes(side, lane);
    if (index < 0 || index >= list.length) return;
    double nx;
    if (index == 0) {
      nx = 0;
    } else if (index == list.length - 1) {
      nx = 1;
    } else {
      const eps = 1e-4;
      nx = x.clamp(list[index - 1].x + eps, list[index + 1].x - eps);
    }
    list[index] = CurveNode(x: nx, y: y.clamp(0.0, 1.0), step: list[index].step);
    preset = TransitionPreset.custom;
  }

  /// Remove an interior node. End points cannot be removed.
  bool removeNode(DeckSide side, CurveLane lane, int index) {
    final list = nodes(side, lane);
    if (index <= 0 || index >= list.length - 1) return false;
    list.removeAt(index);
    preset = TransitionPreset.custom;
    return true;
  }

  /// Toggle the segment starting at node [index] between linear ramp and 90-degree step.
  void toggleStep(DeckSide side, CurveLane lane, int index) {
    final list = nodes(side, lane);
    if (index < 0 || index >= list.length - 1) return;
    final n = list[index];
    list[index] = CurveNode(x: n.x, y: n.y, step: !n.step);
    preset = TransitionPreset.custom;
  }
}

/// `m:ss`.
String formatClock(double seconds) {
  if (!seconds.isFinite || seconds < 0) seconds = 0;
  final total = seconds.floor();
  final m = total ~/ 60;
  final s = total % 60;
  return '$m:${s.toString().padLeft(2, '0')}';
}

/// "154 bpm" (one decimal when the tempo is fractional).
String formatBpm(double bpm) {
  if (bpm <= 0) return '— bpm';
  final rounded = bpm.roundToDouble();
  final text = (bpm - rounded).abs() < 0.05 ? rounded.toStringAsFixed(0) : bpm.toStringAsFixed(1);
  return '$text bpm';
}

/// Badge text for a transition, e.g. "8 bars • Auto".
String transitionLabel(int bars, TransitionPreset preset) => '$bars bars • ${preset.label}';
