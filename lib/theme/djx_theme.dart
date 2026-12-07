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

  // Glass: translucent fills and hairlines used on top of the ambient background.
  static const glassFill = Color(0x14FFFFFF);
  static const glassFillStrong = Color(0x1FFFFFFF);
  static const glassHover = Color(0x0DFFFFFF);
  static const glassEdge = Color(0x24FFFFFF);
  static const scrim = Color(0x8A000000);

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

  /// Text on glass: brighter, a step heavier and slightly tracked out so it stays legible over a
  /// moving, blurred background (tracking tightens as the size grows).
  static TextStyle vibrant(double size, {Color color = DjxColors.textPrimary, FontWeight weight = FontWeight.w700}) =>
      TextStyle(
        color: color,
        fontSize: size,
        fontWeight: weight,
        letterSpacing: size <= 13 ? 0.2 : (size >= 20 ? -0.02 * size : 0),
        fontFeatures: const [FontFeature.tabularFigures()],
      );
}

/// Popup menus and dialogs: frosted, near-solid (they dim what is behind them), with the same
/// bright hairline as the glass surfaces.
const _menuShape = RoundedRectangleBorder(
  borderRadius: BorderRadius.all(Radius.circular(14)),
  side: BorderSide(color: DjxColors.glassEdge),
);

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
      backgroundColor: Color(0xF5161820),
      surfaceTintColor: Colors.transparent,
      barrierColor: DjxColors.scrim,
      elevation: 24,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.all(Radius.circular(22)),
        side: BorderSide(color: DjxColors.glassEdge),
      ),
    ),
    popupMenuTheme: const PopupMenuThemeData(
      color: Color(0xF51A1D25),
      surfaceTintColor: Colors.transparent,
      elevation: 12,
      shape: _menuShape,
    ),
    drawerTheme: const DrawerThemeData(
      backgroundColor: Colors.transparent,
      scrimColor: Color(0x52000000),
      elevation: 0,
    ),
    hoverColor: DjxColors.glassHover,
    highlightColor: const Color(0x0AFFFFFF),
    snackBarTheme: const SnackBarThemeData(
      backgroundColor: Color(0xF21B1E26),
      contentTextStyle: TextStyle(color: DjxColors.textPrimary, fontWeight: FontWeight.w600),
      behavior: SnackBarBehavior.floating,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.all(Radius.circular(14)),
        side: BorderSide(color: DjxColors.glassEdge),
      ),
    ),
    sliderTheme: const SliderThemeData(
      activeTrackColor: DjxColors.accent,
      inactiveTrackColor: DjxColors.pill,
      thumbColor: DjxColors.textPrimary,
      trackHeight: 3,
    ),
    progressIndicatorTheme: const ProgressIndicatorThemeData(color: DjxColors.accent, linearTrackColor: DjxColors.pill),
    tooltipTheme: const TooltipThemeData(
      decoration: BoxDecoration(
        color: Color(0xF0262932),
        borderRadius: BorderRadius.all(Radius.circular(8)),
        border: Border.fromBorderSide(BorderSide(color: DjxColors.glassEdge)),
      ),
      textStyle: TextStyle(color: DjxColors.textPrimary, fontSize: 12, fontWeight: FontWeight.w500),
    ),
    iconTheme: const IconThemeData(color: DjxColors.textPrimary),
    textTheme: const TextTheme(
      bodyMedium: TextStyle(color: DjxColors.textPrimary),
      bodySmall: TextStyle(color: DjxColors.textSecondary),
    ),
    inputDecorationTheme: const InputDecorationTheme(
      filled: true,
      fillColor: DjxColors.glassFill,
      border: OutlineInputBorder(
        borderSide: BorderSide(color: DjxColors.glassEdge),
        borderRadius: BorderRadius.all(Radius.circular(12)),
      ),
      enabledBorder: OutlineInputBorder(
        borderSide: BorderSide(color: DjxColors.glassEdge),
        borderRadius: BorderRadius.all(Radius.circular(12)),
      ),
      focusedBorder: OutlineInputBorder(
        borderSide: BorderSide(color: DjxColors.accent, width: 1.4),
        borderRadius: BorderRadius.all(Radius.circular(12)),
      ),
    ),
  );
}
