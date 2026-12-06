import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';

import '../models/mix_models.dart';
import '../src/rust/api.dart';
import '../theme/djx_theme.dart';

/// Horizontal window of the editor, in master beats (0 = overlap start).
@immutable
class EditorViewport {
  const EditorViewport({required this.beatStart, required this.beatEnd});

  /// Overlap of [beats] with some context either side (or the overlap only when [fine]).
  factory EditorViewport.forOverlap(int beats, {bool fine = false}) {
    if (fine) return EditorViewport(beatStart: 0, beatEnd: beats.toDouble());
    final pad = math.max(1.0, beats / 8.0);
    return EditorViewport(beatStart: -pad, beatEnd: beats + pad);
  }

  final double beatStart;
  final double beatEnd;

  double get span => beatEnd - beatStart;
  double pxPerBeat(double width) => width / span;
  double beatToX(double beat, double width) => (beat - beatStart) / span * width;
  double xToBeat(double x, double width) => beatStart + x / width * span;

  @override
  bool operator ==(Object other) => other is EditorViewport && other.beatStart == beatStart && other.beatEnd == beatEnd;

  @override
  int get hashCode => Object.hash(beatStart, beatEnd);
}

/// Vertical layout of the waveform stage: outgoing lane on top, play pill gap, incoming lane,
/// and room for the bar selector pill at the bottom.
@immutable
class StageLayout {
  const StageLayout(this.size);
  final Size size;

  static const double gap = 56;
  static const double topPad = 22;
  static const double bottomPad = 50;

  double get laneHeight => math.max(24, (size.height - gap - topPad - bottomPad) / 2);
  Rect get topLane => Rect.fromLTWH(0, topPad, size.width, laneHeight);
  Rect get bottomLane => Rect.fromLTWH(0, topPad + laneHeight + gap, size.width, laneHeight);
  Rect lane(DeckSide side) => side == DeckSide.outgoing ? topLane : bottomLane;
  double get gapCenterY => topPad + laneHeight + gap / 2;
  double get gridTop => topLane.top;
  double get gridBottom => bottomLane.bottom;
}

/// One deck's waveform and its mapping from master beats to source seconds.
@immutable
class WaveformLane {
  const WaveformLane({required this.data, required this.cueSecs, required this.secsPerBeat});
  final WaveformData? data;

  /// Source time at master beat 0.
  final double cueSecs;
  final double secsPerBeat;

  double srcAt(double beat) => cueSecs + beat * secsPerBeat;
}

/// Beat/bar grid and the two mirrored 3-band waveforms (low blue, mid amber, high white).
class StackedWaveformPainter extends CustomPainter {
  StackedWaveformPainter({required this.viewport, required this.beats, required this.outgoing, required this.incoming});

  final EditorViewport viewport;

  /// Overlap length in beats.
  final int beats;
  final WaveformLane outgoing;
  final WaveformLane incoming;

  static const double _barStep = 3.0;
  static const double _barWidth = 2.0;

  @override
  void paint(Canvas canvas, Size size) {
    final layout = StageLayout(size);
    final w = size.width;

    // Overlap region tint.
    final x0 = viewport.beatToX(0, w);
    final x1 = viewport.beatToX(beats.toDouble(), w);
    canvas.drawRect(
      Rect.fromLTRB(x0, layout.gridTop - 6, x1, layout.gridBottom + 6),
      Paint()..color = DjxColors.overlapTint,
    );

    _paintGrid(canvas, size, layout);
    _paintLane(canvas, layout.topLane, outgoing, audible: (b) => b < beats);
    _paintLane(canvas, layout.bottomLane, incoming, audible: (b) => b >= 0);
  }

  void _paintGrid(Canvas canvas, Size size, StageLayout layout) {
    final w = size.width;
    final beatPaint = Paint()
      ..color = DjxColors.gridBeat
      ..strokeWidth = 1;
    final barPaint = Paint()
      ..color = DjxColors.gridBar
      ..strokeWidth = 1;
    final first = viewport.beatStart.ceil();
    final last = viewport.beatEnd.floor();
    final pxPerBeat = viewport.pxPerBeat(w);
    final showBeats = pxPerBeat >= 4;
    for (var b = first; b <= last; b++) {
      final isBar = b % 4 == 0;
      if (!isBar && !showBeats) continue;
      final x = viewport.beatToX(b.toDouble(), w).roundToDouble() + 0.5;
      canvas.drawLine(Offset(x, layout.gridTop), Offset(x, layout.gridBottom), isBar ? barPaint : beatPaint);
      // Bar numbers along the top, inside the overlap.
      if (isBar && b >= 0 && b < beats && pxPerBeat * 4 >= 18) {
        final tp = TextPainter(
          text: TextSpan(
            text: '${b ~/ 4 + 1}',
            style: const TextStyle(color: DjxColors.textMuted, fontSize: 10, fontWeight: FontWeight.w600),
          ),
          textDirection: TextDirection.ltr,
        )..layout();
        tp.paint(canvas, Offset(x + 4, layout.gridTop - 16));
      }
    }
  }

  void _paintLane(Canvas canvas, Rect rect, WaveformLane lane, {required bool Function(double beat) audible}) {
    final data = lane.data;
    final mid = rect.center.dy;
    final half = rect.height / 2 - 2;
    // Centre line.
    canvas.drawLine(
      Offset(rect.left, mid),
      Offset(rect.right, mid),
      Paint()
        ..color = DjxColors.divider
        ..strokeWidth = 1,
    );
    if (data == null || data.low.isEmpty) return;

    final pps = data.peaksPerSecond;
    final n = data.low.length;
    final w = rect.width;
    final cols = (w / _barStep).floor();
    final bright = [<double>[], <double>[], <double>[]];
    final dim = [<double>[], <double>[], <double>[]];
    final bands = [data.low, data.mid, data.high];

    for (var c = 0; c < cols; c++) {
      final xa = c * _barStep;
      final ba = viewport.xToBeat(xa, w);
      final bb = viewport.xToBeat(xa + _barStep, w);
      final i0 = (lane.srcAt(ba) * pps).floor();
      final i1 = math.max(i0 + 1, (lane.srcAt(bb) * pps).ceil());
      if (i1 <= 0 || i0 >= n) continue;
      final from = math.max(0, i0);
      final to = math.min(n, i1);
      final x = rect.left + xa + _barWidth / 2;
      final target = audible((ba + bb) / 2) ? bright : dim;
      for (var band = 0; band < 3; band++) {
        final values = bands[band];
        var peak = 0;
        for (var i = from; i < to; i++) {
          if (values[i] > peak) peak = values[i];
        }
        if (peak == 0) continue;
        final h = math.max(0.75, peak / 255.0 * half);
        target[band].addAll([x, mid - h, x, mid + h]);
      }
    }

    const colors = [DjxColors.low, DjxColors.mid, DjxColors.high];
    for (var band = 0; band < 3; band++) {
      final paint = Paint()
        ..color = colors[band]
        ..strokeWidth = _barWidth
        ..strokeCap = StrokeCap.butt;
      if (bright[band].isNotEmpty) {
        canvas.drawRawPoints(ui.PointMode.lines, Float32List.fromList(bright[band]), paint);
      }
      if (dim[band].isNotEmpty) {
        canvas.drawRawPoints(
          ui.PointMode.lines,
          Float32List.fromList(dim[band]),
          paint..color = colors[band].withValues(alpha: 0.28),
        );
      }
    }
  }

  @override
  bool shouldRepaint(covariant StackedWaveformPainter old) =>
      old.viewport != viewport ||
      old.beats != beats ||
      old.outgoing.data != outgoing.data ||
      old.outgoing.cueSecs != outgoing.cueSecs ||
      old.outgoing.secsPerBeat != outgoing.secsPerBeat ||
      old.incoming.data != incoming.data ||
      old.incoming.cueSecs != incoming.cueSecs ||
      old.incoming.secsPerBeat != incoming.secsPerBeat;
}

/// 2 px green playhead spanning both waveforms. Repaints from [beat] only.
class PlayheadPainter extends CustomPainter {
  PlayheadPainter({required this.beat, required this.viewport}) : super(repaint: beat);

  final ValueListenable<double> beat;
  final EditorViewport viewport;

  @override
  void paint(Canvas canvas, Size size) {
    final layout = StageLayout(size);
    final x = viewport.beatToX(beat.value, size.width);
    if (x < 0 || x > size.width) return;
    final paint = Paint()
      ..color = DjxColors.accent
      ..strokeWidth = 2;
    canvas.drawLine(Offset(x, layout.gridTop - 8), Offset(x, layout.gridBottom + 8), paint);
    canvas.drawCircle(Offset(x, layout.gridTop - 8), 3.5, Paint()..color = DjxColors.accent);
  }

  @override
  bool shouldRepaint(covariant PlayheadPainter old) => old.viewport != viewport || old.beat != beat;
}
