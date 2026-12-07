import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/mix_models.dart';
import '../src/rust/api.dart';
import '../theme/djx_theme.dart';
import 'stacked_waveform_painter.dart';

/// Identifies one node on one curve.
@immutable
class CurveNodeRef {
  const CurveNodeRef(this.side, this.lane, this.index);
  final DeckSide side;
  final CurveLane lane;
  final int index;

  @override
  bool operator ==(Object other) =>
      other is CurveNodeRef && other.side == side && other.lane == lane && other.index == index;

  @override
  int get hashCode => Object.hash(side, lane, index);
}

/// A hit on a curve segment.
@immutable
class CurveSegmentHit {
  const CurveSegmentHit(this.side, this.lane, this.segment, this.x);
  final DeckSide side;
  final CurveLane lane;
  final int segment;

  /// Normalised overlap position of the hit (0..1).
  final double x;
}

/// Pure geometry/hit-testing for the curve overlay (unit-testable without widgets).
class CurveGeometry {
  CurveGeometry({required this.draft, required this.viewport, required this.size, required this.focus});

  final TransitionDraft draft;
  final EditorViewport viewport;
  final Size size;
  final CurveFocus focus;

  static const double nodeHitRadius = 14;
  static const double segmentHitDistance = 10;

  StageLayout get layout => StageLayout(size);
  int get beats => draft.beats;

  Iterable<CurveLane> get focusedLanes => CurveLane.values.where(focus.includes);

  Offset nodeOffset(DeckSide side, CurveNode n) {
    final rect = layout.lane(side);
    return Offset(viewport.beatToX(n.x * beats, size.width), rect.top + (1 - n.y) * rect.height);
  }

  double xToOverlap(double px) => viewport.xToBeat(px, size.width) / beats;

  double yToValue(DeckSide side, double py) {
    final rect = layout.lane(side);
    return (1 - (py - rect.top) / rect.height).clamp(0.0, 1.0);
  }

  DeckSide? sideAt(double py, {double margin = 10}) {
    final l = layout;
    if (py >= l.topLane.top - margin && py <= l.topLane.bottom + margin) return DeckSide.outgoing;
    if (py >= l.bottomLane.top - margin && py <= l.bottomLane.bottom + margin) return DeckSide.incoming;
    return null;
  }

  CurveNodeRef? hitNode(Offset p) {
    CurveNodeRef? best;
    var bestDist = nodeHitRadius;
    for (final side in DeckSide.values) {
      for (final lane in focusedLanes) {
        final nodes = draft.nodes(side, lane);
        for (var i = 0; i < nodes.length; i++) {
          final d = (nodeOffset(side, nodes[i]) - p).distance;
          if (d <= bestDist) {
            bestDist = d;
            best = CurveNodeRef(side, lane, i);
          }
        }
      }
    }
    return best;
  }

  CurveSegmentHit? hitSegment(Offset p) {
    final side = sideAt(p.dy);
    if (side == null) return null;
    final x = xToOverlap(p.dx);
    if (x < 0 || x > 1) return null;
    final rect = layout.lane(side);
    CurveSegmentHit? best;
    var bestDist = segmentHitDistance;
    for (final lane in focusedLanes) {
      final y = draft.valueAt(side, lane, x);
      final py = rect.top + (1 - y) * rect.height;
      final d = (p.dy - py).abs();
      if (d <= bestDist) {
        bestDist = d;
        final nodes = draft.nodes(side, lane);
        var seg = 0;
        for (var i = 0; i < nodes.length - 1; i++) {
          if (nodes[i].x <= x) seg = i;
        }
        best = CurveSegmentHit(side, lane, seg, x);
      }
    }
    return best;
  }
}

enum _DragMode { none, node, slip, scrub, pinch }

/// How far two fingers must spread (or close) for one bars step. Re-armed after each step, so a
/// long pinch walks 2 → 4 → 8 → 16 level by level.
const double kPinchStepRatio = 1.3;

/// Ctrl/Cmd + scroll-wheel travel for one bars step on desktop.
const double kWheelStepPixels = 60;

/// Interactive Cyan/Yellow/Pink automation curves drawn across both waveforms.
///
/// * drag a node (snapped to the beat grid unless snapping is off)
/// * tap a curve segment to insert a node (or toggle linear/step in step mode)
/// * double-tap, right-click or long-press a node to delete it
/// * drag the lower waveform sideways to slip the incoming track by whole beats
/// * tap or drag elsewhere to move the playhead
/// * pinch out (two fingers apart) for a longer overlap, pinch in for a shorter one; Ctrl + wheel
///   or a trackpad pinch does the same on desktop
class AutomationCurveLayer extends StatefulWidget {
  const AutomationCurveLayer({
    super.key,
    required this.draft,
    required this.revision,
    required this.viewport,
    required this.focus,
    required this.snapToGrid,
    required this.stepMode,
    required this.fineMode,
    required this.onCurvesChanged,
    required this.onCurvesCommitted,
    required this.onSeek,
    required this.onSlip,
    required this.onSlipEnd,
    this.onZoomStep,
  });

  final TransitionDraft draft;

  /// Bumped by the parent whenever [draft] is mutated, so the overlay repaints.
  final int revision;
  final EditorViewport viewport;
  final CurveFocus focus;
  final bool snapToGrid;
  final bool stepMode;
  final bool fineMode;

  /// Curves changed during a gesture (live preview / hot-swap).
  final VoidCallback onCurvesChanged;

  /// A gesture finished; persist.
  final VoidCallback onCurvesCommitted;

  /// Move the playhead to a master beat.
  final ValueChanged<double> onSeek;

  /// New incoming slip offset (whole beats) during a drag.
  final ValueChanged<int> onSlip;
  final VoidCallback onSlipEnd;

  /// Pinch zoom: `+1` = one level more bars (fingers apart), `-1` = one level fewer.
  final ValueChanged<int>? onZoomStep;

  @override
  State<AutomationCurveLayer> createState() => _AutomationCurveLayerState();
}

class _AutomationCurveLayerState extends State<AutomationCurveLayer> {
  _DragMode _mode = _DragMode.none;
  CurveNodeRef? _active;
  CurveNodeRef? _hover;
  double _slipStartX = 0;
  int _slipStartOffset = 0;
  CurveNodeRef? _lastTapNode;
  DateTime _lastTapTime = DateTime.fromMillisecondsSinceEpoch(0);
  MouseCursor _cursor = SystemMouseCursors.precise;

  /// Two or more fingers have touched during this gesture; stays set until every finger lifts so
  /// the last finger up does not turn into a scrub or slip.
  bool _pinching = false;
  double _pinchBase = 1;
  double _wheel = 0;

  /// Where the first finger of the current gesture went down. The scale recognizer reports its
  /// start point after the touch slop, so nodes are hit-tested here instead.
  final Map<int, Offset> _down = {};
  Offset? _firstDown;

  CurveGeometry _geometry(Size size) =>
      CurveGeometry(draft: widget.draft, viewport: widget.viewport, size: size, focus: widget.focus);

  double _snapX(double beat) {
    final beats = widget.draft.beats;
    var b = beat.clamp(0.0, beats.toDouble());
    if (widget.snapToGrid) {
      final res = widget.fineMode ? 0.25 : 1.0;
      b = (b / res).roundToDouble() * res;
    }
    return b / beats;
  }

  void _removeNode(CurveNodeRef ref) {
    if (widget.draft.removeNode(ref.side, ref.lane, ref.index)) {
      _active = null;
      _hover = null;
      widget.onCurvesChanged();
      widget.onCurvesCommitted();
    }
  }

  void _onTapUp(TapUpDetails d, Size size) {
    final g = _geometry(size);
    final p = d.localPosition;
    final node = g.hitNode(p);
    if (node != null) {
      final now = DateTime.now();
      if (_lastTapNode == node && now.difference(_lastTapTime) < const Duration(milliseconds: 350)) {
        _lastTapNode = null;
        _removeNode(node);
      } else {
        _lastTapNode = node;
        _lastTapTime = now;
        setState(() => _active = node);
      }
      return;
    }
    _lastTapNode = null;
    final seg = g.hitSegment(p);
    if (seg != null) {
      if (widget.stepMode) {
        widget.draft.toggleStep(seg.side, seg.lane, seg.segment);
      } else {
        final beat = widget.viewport.xToBeat(p.dx, size.width);
        final index = widget.draft.insertNode(seg.side, seg.lane, _snapX(beat));
        _active = CurveNodeRef(seg.side, seg.lane, index);
      }
      widget.onCurvesChanged();
      widget.onCurvesCommitted();
      return;
    }
    final side = g.sideAt(p.dy, margin: 0);
    final beat = widget.viewport.xToBeat(p.dx, size.width);
    if (widget.fineMode && side != null && beat >= 0 && beat <= widget.draft.beats) {
      // Insertion mode: tapping anywhere in a lane adds a node at the tapped value.
      final lane = g.focusedLanes.first;
      final index = widget.draft.insertNode(side, lane, _snapX(beat), y: g.yToValue(side, p.dy));
      _active = CurveNodeRef(side, lane, index);
      widget.onCurvesChanged();
      widget.onCurvesCommitted();
      return;
    }
    widget.onSeek(beat);
  }

  void _onSecondaryTap(TapUpDetails d, Size size) {
    final node = _geometry(size).hitNode(d.localPosition);
    if (node != null) _removeNode(node);
  }

  void _onLongPress(LongPressStartDetails d, Size size) {
    final g = _geometry(size);
    final node = g.hitNode(d.localPosition);
    if (node != null) {
      _removeNode(node);
      return;
    }
    final seg = g.hitSegment(d.localPosition);
    if (seg != null) {
      widget.draft.toggleStep(seg.side, seg.lane, seg.segment);
      widget.onCurvesChanged();
      widget.onCurvesCommitted();
    }
  }

  void _onScaleStart(ScaleStartDetails d, Size size) {
    if (d.pointerCount >= 2) {
      _pinching = true;
      _mode = _DragMode.pinch;
      _pinchBase = 1;
      return;
    }
    if (_pinching) return;
    _onPanStart(_firstDown ?? d.localFocalPoint, size);
  }

  void _onScaleUpdate(ScaleUpdateDetails d, Size size) {
    if (_mode == _DragMode.pinch) {
      if (d.pointerCount < 2) return;
      final ratio = d.scale / _pinchBase;
      if (ratio >= kPinchStepRatio) {
        _pinchBase = d.scale;
        widget.onZoomStep?.call(1);
      } else if (ratio <= 1 / kPinchStepRatio) {
        _pinchBase = d.scale;
        widget.onZoomStep?.call(-1);
      }
      return;
    }
    _onPanUpdate(d.localFocalPoint, size);
  }

  void _onScaleEnd(ScaleEndDetails d) {
    _onPanEnd();
    // The recognizer also ends (and restarts) a phase whenever a finger is added or lifted.
    if (d.pointerCount == 0) _pinching = false;
  }

  void _onPointerSignal(PointerSignalEvent e) {
    if (e is! PointerScrollEvent || widget.onZoomStep == null) return;
    final keys = HardwareKeyboard.instance;
    if (!keys.isControlPressed && !keys.isMetaPressed) return;
    GestureBinding.instance.pointerSignalResolver.register(e, (event) {
      final dy = (event as PointerScrollEvent).scrollDelta.dy;
      if (_wheel != 0 && dy.sign != _wheel.sign) _wheel = 0;
      _wheel += dy;
      if (_wheel.abs() >= kWheelStepPixels) {
        // Wheel up (away from you) zooms in: more bars, like spreading two fingers.
        widget.onZoomStep?.call(_wheel < 0 ? 1 : -1);
        _wheel = 0;
      }
    });
  }

  void _onPanStart(Offset p, Size size) {
    final g = _geometry(size);
    final node = g.hitNode(p);
    if (node != null) {
      _mode = _DragMode.node;
      setState(() => _active = node);
      return;
    }
    if (g.sideAt(p.dy, margin: 0) == DeckSide.incoming) {
      _mode = _DragMode.slip;
      _slipStartX = p.dx;
      _slipStartOffset = widget.draft.offsetBeats;
      return;
    }
    _mode = _DragMode.scrub;
    widget.onSeek(widget.viewport.xToBeat(p.dx, size.width));
  }

  void _onPanUpdate(Offset p, Size size) {
    switch (_mode) {
      case _DragMode.node:
        final ref = _active;
        if (ref == null) return;
        final g = _geometry(size);
        final x = _snapX(widget.viewport.xToBeat(p.dx, size.width));
        widget.draft.moveNode(ref.side, ref.lane, ref.index, x, g.yToValue(ref.side, p.dy));
        widget.onCurvesChanged();
      case _DragMode.slip:
        final pxPerBeat = widget.viewport.pxPerBeat(size.width);
        final delta = ((p.dx - _slipStartX) / pxPerBeat).round();
        final next = (_slipStartOffset + delta).clamp(-256, 256);
        if (next != widget.draft.offsetBeats) widget.onSlip(next);
      case _DragMode.scrub:
        widget.onSeek(widget.viewport.xToBeat(p.dx, size.width));
      case _DragMode.none:
      case _DragMode.pinch:
        break;
    }
  }

  void _onPanEnd() {
    switch (_mode) {
      case _DragMode.node:
        widget.onCurvesCommitted();
      case _DragMode.slip:
        widget.onSlipEnd();
      case _DragMode.scrub:
      case _DragMode.none:
      case _DragMode.pinch:
        break;
    }
    _mode = _DragMode.none;
  }

  void _onHover(PointerHoverEvent e, Size size) {
    final g = _geometry(size);
    final node = g.hitNode(e.localPosition);
    MouseCursor cursor;
    if (node != null) {
      cursor = SystemMouseCursors.grab;
    } else if (g.hitSegment(e.localPosition) != null) {
      cursor = SystemMouseCursors.copy;
    } else if (g.sideAt(e.localPosition.dy, margin: 0) == DeckSide.incoming) {
      cursor = SystemMouseCursors.resizeLeftRight;
    } else {
      cursor = SystemMouseCursors.precise;
    }
    if (node != _hover || cursor != _cursor) {
      setState(() {
        _hover = node;
        _cursor = cursor;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final size = constraints.biggest;
        return MouseRegion(
          cursor: _mode == _DragMode.node ? SystemMouseCursors.grabbing : _cursor,
          onHover: (e) => _onHover(e, size),
          onExit: (_) => setState(() => _hover = null),
          child: Listener(
            onPointerSignal: _onPointerSignal,
            onPointerDown: (e) {
              if (_down.isEmpty) _firstDown = e.localPosition;
              _down[e.pointer] = e.localPosition;
            },
            onPointerUp: (e) => _down.remove(e.pointer),
            onPointerCancel: (e) => _down.remove(e.pointer),
            child: GestureDetector(
              behavior: HitTestBehavior.opaque,
              // Hit-test nodes where the pointer went down, not after the touch slop.
              dragStartBehavior: DragStartBehavior.down,
              onTapUp: (d) => _onTapUp(d, size),
              onSecondaryTapUp: (d) => _onSecondaryTap(d, size),
              onLongPressStart: (d) => _onLongPress(d, size),
              // Scale is a superset of pan: one finger drags nodes / slips / scrubs, two pinch.
              onScaleStart: (d) => _onScaleStart(d, size),
              onScaleUpdate: (d) => _onScaleUpdate(d, size),
              onScaleEnd: _onScaleEnd,
              child: CustomPaint(
                size: size,
                painter: AutomationCurvePainter(
                  draft: widget.draft,
                  revision: widget.revision,
                  viewport: widget.viewport,
                  focus: widget.focus,
                  active: _active,
                  hover: _hover,
                ),
              ),
            ),
          ),
        );
      },
    );
  }
}

/// Crisp 2.5 px curve polylines with 10 px node handles.
class AutomationCurvePainter extends CustomPainter {
  AutomationCurvePainter({
    required this.draft,
    required this.revision,
    required this.viewport,
    required this.focus,
    this.active,
    this.hover,
  });

  final TransitionDraft draft;
  final int revision;
  final EditorViewport viewport;
  final CurveFocus focus;
  final CurveNodeRef? active;
  final CurveNodeRef? hover;

  static const _drawOrder = [CurveLane.fx, CurveLane.eq, CurveLane.volume];

  @override
  void paint(Canvas canvas, Size size) {
    final g = CurveGeometry(draft: draft, viewport: viewport, size: size, focus: focus);
    final w = size.width;
    for (final side in DeckSide.values) {
      final rect = g.layout.lane(side);
      // Unfocused lanes first so focused ones sit on top.
      final lanes = [..._drawOrder.where((l) => !focus.includes(l)), ..._drawOrder.where(focus.includes)];
      for (final lane in lanes) {
        final focused = focus.includes(lane);
        final nodes = draft.nodes(side, lane);
        if (nodes.isEmpty) continue;
        final color = lane.color.withValues(alpha: focused ? 1.0 : 0.22);
        final stroke = Paint()
          ..color = color
          ..strokeWidth = 2.5
          ..style = PaintingStyle.stroke
          ..strokeJoin = StrokeJoin.round
          ..strokeCap = StrokeCap.round;

        double py(double y) => rect.top + (1 - y) * rect.height;
        final pts = [for (final n in nodes) g.nodeOffset(side, n)];

        // Held values outside the overlap, faint.
        final ext = Paint()
          ..color = lane.color.withValues(alpha: focused ? 0.25 : 0.08)
          ..strokeWidth = 1.5;
        canvas.drawLine(Offset(0, py(nodes.first.y)), pts.first, ext);
        canvas.drawLine(pts.last, Offset(w, py(nodes.last.y)), ext);

        final path = Path()..moveTo(pts.first.dx, pts.first.dy);
        for (var i = 0; i < nodes.length - 1; i++) {
          if (nodes[i].step) {
            path.lineTo(pts[i + 1].dx, pts[i].dy);
          }
          path.lineTo(pts[i + 1].dx, pts[i + 1].dy);
        }
        canvas.drawPath(path, stroke);

        if (!focused) continue;
        for (var i = 0; i < nodes.length; i++) {
          final ref = CurveNodeRef(side, lane, i);
          final isActive = ref == active;
          final isHover = ref == hover;
          final r = isActive ? 7.0 : (isHover ? 6.0 : 5.0);
          if (isActive || isHover) {
            canvas.drawCircle(pts[i], r + 5, Paint()..color = lane.color.withValues(alpha: 0.18));
          }
          canvas.drawCircle(pts[i], r, Paint()..color = lane.color);
          canvas.drawCircle(
            pts[i],
            r,
            Paint()
              ..color = DjxColors.stage
              ..style = PaintingStyle.stroke
              ..strokeWidth = 1.5,
          );
        }
      }
    }
  }

  @override
  bool shouldRepaint(covariant AutomationCurvePainter old) =>
      old.revision != revision ||
      old.draft != draft ||
      old.viewport != viewport ||
      old.focus != focus ||
      old.active != active ||
      old.hover != hover;
}
