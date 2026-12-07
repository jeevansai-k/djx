import 'package:material_ui/material_ui.dart';

import '../models/mix_models.dart';
import '../src/rust/api.dart';
import '../theme/djx_theme.dart';
import '../theme/glass.dart';

/// Inline pill between two playlist tracks, e.g. "8 bars • Auto". Tapping opens the editor.
class TransitionBadge extends StatelessWidget {
  const TransitionBadge({
    super.key,
    required this.bars,
    required this.preset,
    this.beatmatched = true,
    this.keyScore = 100,
    this.active = false,
    this.onTap,
  });

  final int bars;
  final TransitionPreset preset;
  final bool beatmatched;

  /// Camelot compatibility 0..100.
  final double keyScore;

  /// Currently mixing (playlist playback) or being auditioned.
  final bool active;
  final VoidCallback? onTap;

  Color get _compatColor {
    if (keyScore >= 85) return DjxColors.accent;
    if (keyScore >= 55) return DjxColors.eq;
    return DjxColors.danger;
  }

  @override
  Widget build(BuildContext context) {
    final label = transitionLabel(bars, preset);
    final custom = preset == TransitionPreset.custom;
    return Semantics(
      button: true,
      label: 'Transition, $label',
      child: SizedBox(
        height: 36,
        child: Row(
          children: [
            const SizedBox(width: 28),
            const _Connector(),
            const SizedBox(width: 10),
            Pressable(
              child: Material(
                color: active ? DjxColors.accentDim : DjxColors.glassFill,
                shape: StadiumBorder(
                  side: BorderSide(color: active ? DjxColors.accent : DjxColors.glassEdge, width: 1),
                ),
                clipBehavior: Clip.antiAlias,
                child: InkWell(
                  onTap: onTap,
                  child: Padding(
                    padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        CustomPaint(
                          size: const Size(16, 12),
                          painter: _BlendGlyph(active: active),
                        ),
                        const SizedBox(width: 8),
                        Text(
                          label,
                          style: DjxText.meta.copyWith(
                            color: custom ? DjxColors.textPrimary : DjxColors.textSecondary,
                            fontWeight: custom ? FontWeight.w700 : FontWeight.w500,
                          ),
                        ),
                        const SizedBox(width: 8),
                        Tooltip(
                          message: 'Key compatibility ${keyScore.round()}',
                          child: Container(
                            width: 6,
                            height: 6,
                            decoration: BoxDecoration(color: _compatColor, shape: BoxShape.circle),
                          ),
                        ),
                        if (!beatmatched) ...[
                          const SizedBox(width: 6),
                          const Tooltip(
                            message: 'Tempos too far apart to beat-match; tracks keep their own speed',
                            child: Icon(Icons.speed_rounded, size: 14, color: DjxColors.eq),
                          ),
                        ],
                      ],
                    ),
                  ),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _Connector extends StatelessWidget {
  const _Connector();

  @override
  Widget build(BuildContext context) {
    return Container(
      width: 2,
      height: 36,
      decoration: const BoxDecoration(
        gradient: LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: [Color(0x0022C55E), Color(0x6622C55E), Color(0x0022C55E)],
        ),
      ),
    );
  }
}

/// Two crossing ramps: the visual shorthand for a blend.
class _BlendGlyph extends CustomPainter {
  _BlendGlyph({required this.active});
  final bool active;

  @override
  void paint(Canvas canvas, Size size) {
    final out = Paint()
      ..color = DjxColors.volume
      ..strokeWidth = 1.6
      ..style = PaintingStyle.stroke
      ..strokeCap = StrokeCap.round;
    final inc = Paint()
      ..color = active ? DjxColors.accent : DjxColors.textSecondary
      ..strokeWidth = 1.6
      ..style = PaintingStyle.stroke
      ..strokeCap = StrokeCap.round;
    canvas.drawLine(Offset(1, 2), Offset(size.width - 1, size.height - 2), out);
    canvas.drawLine(Offset(1, size.height - 2), Offset(size.width - 1, 2), inc);
  }

  @override
  bool shouldRepaint(covariant _BlendGlyph oldDelegate) => oldDelegate.active != active;
}

/// Small green Camelot key badge (e.g. "3B").
class CamelotBadge extends StatelessWidget {
  const CamelotBadge(this.code, {super.key, this.compact = false});
  final String code;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    if (code.isEmpty) return const SizedBox.shrink();
    return Container(
      padding: EdgeInsets.symmetric(horizontal: compact ? 6 : 8, vertical: compact ? 2 : 3),
      decoration: BoxDecoration(
        color: DjxColors.accentDim,
        borderRadius: BorderRadius.circular(6),
        border: Border.all(color: DjxColors.accent.withValues(alpha: 0.6)),
      ),
      child: Text(
        code,
        style: TextStyle(
          color: DjxColors.accent,
          fontSize: compact ? 11 : 12,
          fontWeight: FontWeight.w800,
          fontFeatures: const [FontFeature.tabularFigures()],
        ),
      ),
    );
  }
}
