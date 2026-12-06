import 'package:material_ui/material_ui.dart';

/// DJX pure-dark palette.
abstract final class DjxColors {
  static const background = Color(0xFF0A0B0D);
  static const stage = Color(0xFF13151A);
  static const elevated = Color(0xFF1B1E26);
  static const pill = Color(0xFF262932);
  static const divider = Color(0xFF23262F);
  static const accent = Color(0xFF22C55E);
  static const accentDim = Color(0x3322C55E);

  static const textPrimary = Color(0xFFF8FAFC);
  static const textSecondary = Color(0xFF9CA3AF);
  static const textMuted = Color(0xFF6B7280);
  static const danger = Color(0xFFEF4444);

  // 3-band waveform.
  static const low = Color(0xFF1D4ED8);
  static const mid = Color(0xFFC86D28);
  static const high = Color(0xFFF8FAFC);

  // Automation curves.
  static const volume = Color(0xFF38BDF8);
  static const eq = Color(0xFFFACC15);
  static const fx = Color(0xFFF472B6);

  // Beat grid.
  static const gridBeat = Color(0x14FFFFFF);
  static const gridBar = Color(0x33FFFFFF);
  static const overlapTint = Color(0x0AFFFFFF);
}

abstract final class DjxText {
  static const title = TextStyle(
    color: DjxColors.textPrimary,
    fontSize: 15,
    fontWeight: FontWeight.w600,
    letterSpacing: -0.1,
  );
  static const subtitle = TextStyle(color: DjxColors.textSecondary, fontSize: 13, fontWeight: FontWeight.w400);
  static const meta = TextStyle(
    color: DjxColors.textSecondary,
    fontSize: 12,
    fontWeight: FontWeight.w500,
    fontFeatures: [FontFeature.tabularFigures()],
  );
  static const heading = TextStyle(
    color: DjxColors.textPrimary,
    fontSize: 26,
    fontWeight: FontWeight.w800,
    letterSpacing: -0.6,
  );
  static const section = TextStyle(color: DjxColors.textPrimary, fontSize: 14, fontWeight: FontWeight.w700);
}

ThemeData buildDjxTheme() {
  const scheme = ColorScheme.dark(
    primary: DjxColors.accent,
    onPrimary: DjxColors.background,
    secondary: DjxColors.accent,
    surface: DjxColors.background,
    onSurface: DjxColors.textPrimary,
    surfaceContainerHighest: DjxColors.elevated,
    error: DjxColors.danger,
  );
  return ThemeData(
    colorScheme: scheme,
    scaffoldBackgroundColor: DjxColors.background,
    canvasColor: DjxColors.background,
    dividerColor: DjxColors.divider,
    splashFactory: InkSparkle.splashFactory,
    appBarTheme: const AppBarTheme(
      backgroundColor: DjxColors.background,
      foregroundColor: DjxColors.textPrimary,
      elevation: 0,
      scrolledUnderElevation: 0,
    ),
    dialogTheme: const DialogThemeData(
      backgroundColor: DjxColors.elevated,
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.all(Radius.circular(16))),
    ),
    popupMenuTheme: const PopupMenuThemeData(
      color: DjxColors.elevated,
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.all(Radius.circular(12))),
    ),
    snackBarTheme: const SnackBarThemeData(
      backgroundColor: DjxColors.elevated,
      contentTextStyle: TextStyle(color: DjxColors.textPrimary),
      behavior: SnackBarBehavior.floating,
    ),
    sliderTheme: const SliderThemeData(
      activeTrackColor: DjxColors.accent,
      inactiveTrackColor: DjxColors.pill,
      thumbColor: DjxColors.textPrimary,
      trackHeight: 3,
    ),
    progressIndicatorTheme: const ProgressIndicatorThemeData(color: DjxColors.accent, linearTrackColor: DjxColors.pill),
    tooltipTheme: const TooltipThemeData(
      decoration: BoxDecoration(color: DjxColors.pill, borderRadius: BorderRadius.all(Radius.circular(8))),
      textStyle: TextStyle(color: DjxColors.textPrimary, fontSize: 12),
    ),
    iconTheme: const IconThemeData(color: DjxColors.textPrimary),
    textTheme: const TextTheme(
      bodyMedium: TextStyle(color: DjxColors.textPrimary),
      bodySmall: TextStyle(color: DjxColors.textSecondary),
    ),
    inputDecorationTheme: const InputDecorationTheme(
      filled: true,
      fillColor: DjxColors.stage,
      border: OutlineInputBorder(borderSide: BorderSide.none, borderRadius: BorderRadius.all(Radius.circular(10))),
    ),
  );
}
