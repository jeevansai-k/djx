import 'dart:math' as math;
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/mix_models.dart';
import '../src/rust/api.dart' as djx;
import '../theme/djx_theme.dart';

/// Beat grid of the outgoing track and where its mix-out (overlap start) may go.
@immutable
class MixOutGrid {
  const MixOutGrid({
    required this.firstBeat,
    required this.period,
    required this.downbeatPhase,
    required this.phraseBars,
    required this.phraseOffset,
    required this.minBeat,
    required this.maxBeat,
  });

  factory MixOutGrid.of(djx.TransitionView v) => MixOutGrid(
    firstBeat: v.outFirstBeat,
    period: v.outBeatPeriod,
    downbeatPhase: v.outDownbeatPhase,
    phraseBars: v.outPhraseBars,
    phraseOffset: v.outPhraseOffset,
    minBeat: v.outCueMinBeat,
    maxBeat: math.max(v.outCueMinBeat, v.outCueMaxBeat),
  );

  final double firstBeat;
  final double period;
  final int downbeatPhase;

  /// Phrase length in bars (0 when no phrase grid was found) and the first phrase bar.
  final int phraseBars;
  final int phraseOffset;
  final int minBeat;
  final int maxBeat;

  bool get hasPhrases => phraseBars > 0;

  double secsOf(int beat) => firstBeat + beat * period;

  /// Bar number (1-based, from the first downbeat) of a beat.
  int barOf(int beat) => ((beat - downbeatPhase) / 4).floor() + 1;

  /// Phrase-line beats in the allowed range.
  Iterable<int> phraseLines() sync* {
    if (!hasPhrases) return;
    final step = 4 * phraseBars;
    final base = downbeatPhase + 4 * phraseOffset;
    var beat = base + ((minBeat - base) / step).ceil() * step;
    for (; beat <= maxBeat; beat += step) {
      yield beat;
    }
  }

  /// The allowed cue nearest to [secs]: a phrase line when [phrases] is on and the track has a
  /// phrase grid with a line in range, else a bar line.
  int snap(double secs, {required bool phrases}) {
    final raw = (secs - firstBeat) / period;
    if (phrases) {
      int? best;
      for (final b in phraseLines()) {
        if (best == null || (b - raw).abs() < (best - raw).abs()) best = b;
      }
      if (best != null) return best;
    }
    final bar = ((raw - downbeatPhase) / 4).round();
    var beat = downbeatPhase + 4 * bar;
    if (beat < minBeat) beat += ((minBeat - beat) / 4).ceil() * 4;
    if (beat > maxBeat) beat -= ((beat - maxBeat) / 4).ceil() * 4;
    return beat.clamp(minBeat, maxBeat);
  }
}

/// Whole-song strip of the outgoing track with the overlap window on it. Drag (or tap) to move
/// where the mix starts; it snaps to phrase lines (bar lines with snapping off). Vocals show as a
/// pink band along the bottom so the mix-out can be kept clear of them.
class MixOutOverview extends StatefulWidget {
  const MixOutOverview({
    super.key,
    required this.wave,
    required this.duration,
    required this.grid,
    required this.cueBeat,
    required this.autoBeat,
    required this.fixed,
    required this.overlapBeats,
    required this.snapToPhrases,
    required this.onChanged,
    required this.onCommit,
    required this.onAuto,
  });

  final djx.WaveformData? wave;
  final double duration;
  final MixOutGrid grid;
  final int cueBeat;
  final int autoBeat;

  /// The cue was placed by hand.
  final bool fixed;
  final int overlapBeats;
  final bool snapToPhrases;

  /// While dragging (live preview).
  final ValueChanged<int> onChanged;

  /// Drag end / tap: place the cue here.
  final ValueChanged<int> onCommit;

  /// Hand the cue back to Auto.
  final VoidCallback onAuto;

  @override
  State<MixOutOverview> createState() => _MixOutOverviewState();
}

class _MixOutOverviewState extends State<MixOutOverview> {
  int? _drag;
  double _grab = 0;

  double _secsAt(double x, double width) => widget.duration <= 0 ? 0 : (x / width).clamp(0.0, 1.0) * widget.duration;

  void _update(double x, double width) {
    final beat = widget.grid.snap(_secsAt(x, width) - _grab, phrases: widget.snapToPhrases);
    if (beat != _drag) {
      HapticFeedback.selectionClick();
      setState(() => _drag = beat);
      widget.onChanged(beat);
    }
  }

  void _commit() {
    final beat = _drag;
    setState(() => _drag = null);
    if (beat != null && beat != widget.cueBeat) widget.onCommit(beat);
  }

  @override
  Widget build(BuildContext context) {
    final g = widget.grid;
    final beat = _drag ?? widget.cueBeat;
    final secs = g.secsOf(beat);
    final onPhrase = g.phraseLines().contains(beat);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        Row(
          children: [
            Text('Mix-out', style: DjxText.vibrant(12, color: DjxColors.textSecondary)),
            const SizedBox(width: 8),
            Text(
              '${formatClock(secs)} · bar ${g.barOf(beat)}${onPhrase ? ' · phrase' : ''}',
              style: DjxText.meta.copyWith(color: DjxColors.textPrimary),
            ),
            const Spacer(),
            if (widget.fixed)
              Tooltip(
                message: 'Let Auto choose where to mix out again',
                child: Material(
                  color: DjxColors.glassFill,
                  shape: const StadiumBorder(side: BorderSide(color: DjxColors.glassEdge)),
                  clipBehavior: Clip.antiAlias,
                  child: InkWell(
                    onTap: widget.onAuto,
                    child: Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 3),
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          const Icon(Icons.auto_awesome_rounded, size: 12, color: DjxColors.accent),
                          const SizedBox(width: 4),
                          Text('Auto', style: DjxText.vibrant(11, color: DjxColors.accent)),
                        ],
                      ),
                    ),
                  ),
                ),
              )
            else
              Text('Auto', style: DjxText.meta.copyWith(color: DjxColors.accent)),
          ],
        ),
        const SizedBox(height: 4),
        Semantics(
          label: 'Mix-out point',
          value: '${formatClock(secs)}, bar ${g.barOf(beat)}',
          hint: 'Drag to move where the mix starts',
          child: LayoutBuilder(
            builder: (context, c) {
              final width = c.maxWidth;
              double xOf(double t) => widget.duration <= 0 ? 0 : t / widget.duration * width;
              return GestureDetector(
                behavior: HitTestBehavior.opaque,
                onHorizontalDragStart: (d) {
                  final start = g.secsOf(beat);
                  final end = g.secsOf(beat + widget.overlapBeats);
                  final t = _secsAt(d.localPosition.dx, width);
                  // Grabbing the window keeps the finger where it took hold; elsewhere it jumps.
                  _grab = t >= start && t <= end ? t - start : 0;
                  _update(d.localPosition.dx, width);
                },
                onHorizontalDragUpdate: (d) => _update(d.localPosition.dx, width),
                onHorizontalDragEnd: (_) => _commit(),
                onHorizontalDragCancel: _commit,
                onTapUp: (d) {
                  _grab = 0;
                  _update(d.localPosition.dx, width);
                  _commit();
                },
                child: SizedBox(
                  height: 46,
                  child: CustomPaint(
                    painter: MixOutPainter(
                      wave: widget.wave,
                      duration: widget.duration,
                      grid: g,
                      windowStart: xOf(secs),
                      windowEnd: xOf(g.secsOf(beat + widget.overlapBeats)),
                      autoX: widget.fixed && widget.autoBeat != beat ? xOf(g.secsOf(widget.autoBeat)) : null,
                      active: _drag != null,
                    ),
                  ),
                ),
              );
            },
          ),
        ),
      ],
    );
  }
}

class MixOutPainter extends CustomPainter {
  MixOutPainter({
    required this.wave,
    required this.duration,
    required this.grid,
    required this.windowStart,
    required this.windowEnd,
    required this.autoX,
    required this.active,
  });

  final djx.WaveformData? wave;
  final double duration;
  final MixOutGrid grid;
  final double windowStart;
  final double windowEnd;
  final double? autoX;
  final bool active;

  @override
  void paint(Canvas canvas, Size size) {
    final w = size.width;
    final h = size.height;
    final rect = RRect.fromRectAndRadius(Offset.zero & size, const Radius.circular(10));
    canvas.drawRRect(rect, Paint()..color = const Color(0x40000000));
    canvas.save();
    canvas.clipRRect(rect);
    double x(double t) => duration <= 0 ? 0 : t / duration * w;
    final mid = (h - 6) / 2;
    final half = mid - 3;
    final data = wave;
    if (data != null && data.low.isNotEmpty && duration > 0) {
      const step = 2.0;
      final cols = (w / step).floor();
      final n = data.low.length;
      final pps = data.peaksPerSecond;
      final bands = [data.low, data.mid, data.high];
      final lists = [<double>[], <double>[], <double>[]];
      for (var c = 0; c < cols; c++) {
        final i0 = (c * step / w * duration * pps).floor().clamp(0, n);
        final i1 = math.max(i0 + 1, ((c + 1) * step / w * duration * pps).ceil()).clamp(0, n);
        final px = c * step + 0.75;
        for (var b = 0; b < 3; b++) {
          var peak = 0;
          for (var i = i0; i < i1; i++) {
            if (bands[b][i] > peak) peak = bands[b][i];
          }
          if (peak == 0) continue;
          final hh = math.max(0.5, peak / 255 * half);
          lists[b].addAll([px, mid - hh, px, mid + hh]);
        }
      }
      const colours = [DjxColors.low, DjxColors.mid, DjxColors.high];
      for (var b = 0; b < 3; b++) {
        if (lists[b].isEmpty) continue;
        canvas.drawRawPoints(
          ui.PointMode.lines,
          Float32List.fromList(lists[b]),
          Paint()
            ..color = colours[b].withValues(alpha: 0.75)
            ..strokeWidth = 1.3,
        );
      }
      // Vocals: a pink band along the bottom, brighter where the singing is clearer.
      if (data.vocal.isNotEmpty && data.vocalRate > 0) {
        final paint = Paint();
        for (var c = 0; c < cols; c++) {
          final i0 = (c * step / w * duration * data.vocalRate).floor().clamp(0, data.vocal.length);
          final i1 = math
              .max(i0 + 1, ((c + 1) * step / w * duration * data.vocalRate).ceil())
              .clamp(0, data.vocal.length);
          var v = 0;
          for (var i = i0; i < i1; i++) {
            v = math.max(v, data.vocal[i]);
          }
          if (v < 77) continue; // below "singing" (0.3)
          paint.color = DjxColors.fx.withValues(alpha: 0.35 + 0.6 * v / 255);
          canvas.drawRect(Rect.fromLTWH(c * step, h - 5, step, 4), paint);
        }
      }
    }
    // Phrase lines in the reachable range.
    final tick = Paint()
      ..color = const Color(0x33FFFFFF)
      ..strokeWidth = 1;
    for (final b in grid.phraseLines()) {
      final px = x(grid.secsOf(b));
      canvas.drawLine(Offset(px, 2), Offset(px, h - 7), tick);
    }
    // Shade what the cue cannot reach.
    final shade = Paint()..color = const Color(0x660A0B0D);
    final lo = x(grid.secsOf(grid.minBeat));
    final hi = windowEnd + (x(grid.secsOf(grid.maxBeat)) - windowStart);
    if (lo > 0) canvas.drawRect(Rect.fromLTRB(0, 0, lo, h), shade);
    if (hi < w) canvas.drawRect(Rect.fromLTRB(hi, 0, w, h), shade);
    // Where Auto would mix out.
    final ax = autoX;
    if (ax != null) {
      final p = Path()
        ..moveTo(ax - 4, 0)
        ..lineTo(ax + 4, 0)
        ..lineTo(ax, 6)
        ..close();
      canvas.drawPath(p, Paint()..color = DjxColors.textSecondary);
    }
    // The overlap window.
    final win = RRect.fromRectAndRadius(
      Rect.fromLTRB(windowStart, 1, math.max(windowEnd, windowStart + 3), h - 1),
      const Radius.circular(5),
    );
    canvas.drawRRect(win, Paint()..color = DjxColors.accent.withValues(alpha: active ? 0.32 : 0.22));
    canvas.drawRRect(
      win,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = active ? 2 : 1.4
        ..color = DjxColors.accent,
    );
    canvas.drawLine(
      Offset(windowStart, 1),
      Offset(windowStart, h - 1),
      Paint()
        ..color = DjxColors.accent
        ..strokeWidth = 3,
    );
    canvas.restore();
  }

  @override
  bool shouldRepaint(covariant MixOutPainter old) =>
      old.wave != wave ||
      old.duration != duration ||
      old.grid != grid ||
      old.windowStart != windowStart ||
      old.windowEnd != windowEnd ||
      old.autoX != autoX ||
      old.active != active;
}
