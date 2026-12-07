import 'dart:ui' show PointMode;

import 'package:material_ui/material_ui.dart';

import '../models/mix_models.dart';
import '../src/rust/api.dart';
import '../theme/djx_theme.dart';
import '../theme/glass.dart';

/// "Presets" label above four equal cards: Custom, ✦ Auto, Fade, Rise.
class PresetSelectorBar extends StatelessWidget {
  const PresetSelectorBar({super.key, required this.selected, required this.onSelected, this.customAvailable = true});

  final TransitionPreset selected;
  final ValueChanged<TransitionPreset> onSelected;

  /// Whether there are custom curves to return to.
  final bool customAvailable;

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        Text('Presets', style: DjxText.vibrant(14)),
        const SizedBox(height: 10),
        Row(
          children: [
            for (var i = 0; i < kPresetOptions.length; i++) ...[
              if (i > 0) const SizedBox(width: 10),
              Expanded(
                child: PresetCard(
                  option: kPresetOptions[i],
                  selected: kPresetOptions[i].preset == selected,
                  enabled: kPresetOptions[i].preset != TransitionPreset.custom || customAvailable,
                  onTap: () => onSelected(kPresetOptions[i].preset),
                ),
              ),
            ],
          ],
        ),
      ],
    );
  }
}

class PresetCard extends StatelessWidget {
  const PresetCard({super.key, required this.option, required this.selected, required this.onTap, this.enabled = true});

  final PresetOption option;
  final bool selected;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final fg = selected ? DjxColors.background : (enabled ? DjxColors.textPrimary : DjxColors.textMuted);
    return Semantics(
      button: true,
      selected: selected,
      label: '${option.label} preset',
      child: Tooltip(
        message: option.description,
        waitDuration: const Duration(milliseconds: 600),
        child: Pressable(
          enabled: enabled,
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 160),
            curve: Curves.easeOut,
            height: 68,
            decoration: BoxDecoration(
              color: selected ? const Color(0xFFFFFFFF) : DjxColors.glassFill,
              borderRadius: BorderRadius.circular(16),
              border: Border.all(color: selected ? const Color(0xFFFFFFFF) : DjxColors.glassEdge),
              boxShadow: selected
                  ? const [BoxShadow(color: Color(0x40FFFFFF), blurRadius: 18, spreadRadius: -6, offset: Offset(0, 4))]
                  : null,
            ),
            child: Material(
              type: MaterialType.transparency,
              child: InkWell(
                borderRadius: BorderRadius.circular(16),
                onTap: enabled ? onTap : null,
                child: Column(
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: [
                    CustomPaint(size: const Size(40, 16), painter: PresetGlyphPainter(option.preset, fg)),
                    const SizedBox(height: 6),
                    Text(
                      option.label,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        color: fg,
                        fontSize: 13,
                        fontWeight: selected ? FontWeight.w800 : FontWeight.w600,
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// A tiny drawing of each preset's curve shape.
class PresetGlyphPainter extends CustomPainter {
  PresetGlyphPainter(this.preset, this.color);
  final TransitionPreset preset;
  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final p = Paint()
      ..color = color
      ..strokeWidth = 1.8
      ..style = PaintingStyle.stroke
      ..strokeCap = StrokeCap.round
      ..strokeJoin = StrokeJoin.round;
    final w = size.width;
    final h = size.height;
    switch (preset) {
      case TransitionPreset.fade:
        canvas.drawLine(Offset(0, 2), Offset(w, h - 2), p);
        canvas.drawLine(Offset(0, h - 2), Offset(w, 2), p..color = color.withValues(alpha: 0.55));
      case TransitionPreset.rise:
        final path = Path()
          ..moveTo(0, h - 2)
          ..quadraticBezierTo(w * 0.4, h - 2, w * 0.5, 2)
          ..lineTo(w * 0.5, h - 2)
          ..lineTo(w, h - 2);
        canvas.drawPath(path, p);
      case TransitionPreset.auto:
        final path = Path()
          ..moveTo(0, 2)
          ..lineTo(w * 0.45, 2)
          ..lineTo(w * 0.55, h - 2)
          ..lineTo(w, h - 2);
        canvas.drawPath(path, p);
        final path2 = Path()
          ..moveTo(0, h - 2)
          ..lineTo(w * 0.45, h - 2)
          ..lineTo(w * 0.55, 2)
          ..lineTo(w, 2);
        canvas.drawPath(path2, p..color = color.withValues(alpha: 0.55));
      case TransitionPreset.custom:
        final pts = [Offset(0, h - 3), Offset(w * 0.3, 3), Offset(w * 0.62, h * 0.6), Offset(w, 4)];
        canvas.drawPoints(PointMode.polygon, pts, p);
        final dot = Paint()..color = color;
        for (final o in pts.skip(1).take(2)) {
          canvas.drawCircle(o, 2.6, dot);
        }
    }
  }

  @override
  bool shouldRepaint(covariant PresetGlyphPainter oldDelegate) =>
      oldDelegate.preset != preset || oldDelegate.color != color;
}
