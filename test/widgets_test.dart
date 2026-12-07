import 'dart:typed_data';

import 'package:djx/models/mix_models.dart';
import 'package:djx/screens/transition_editor_screen.dart';
import 'package:djx/src/rust/api.dart';
import 'package:djx/theme/djx_theme.dart';
import 'package:djx/widgets/automation_curve_layer.dart';
import 'package:djx/widgets/mix_out_overview.dart';
import 'package:djx/widgets/preset_selector_bar.dart';
import 'package:djx/widgets/stacked_waveform_painter.dart';
import 'package:djx/widgets/transition_badge.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

CurveNode n(double x, double y, [bool step = false]) => CurveNode(x: x, y: y, step: step);

TransitionDraft draft() => TransitionDraft.fromSpec(
  TransitionSpec(
    bars: 8,
    preset: TransitionPreset.auto,
    incomingOffsetBeats: 0,
    outgoing: DeckCurves(volume: [n(0, 1), n(1, 0)], eq: [n(0, 1), n(1, 1)], fx: [n(0, 0.5), n(1, 0.5)]),
    incoming: DeckCurves(volume: [n(0, 0), n(1, 1)], eq: [n(0, 1), n(1, 1)], fx: [n(0, 0.5), n(1, 0.5)]),
  ),
);

Widget host(Widget child, {Size size = const Size(800, 400)}) => MaterialApp(
  theme: buildDjxTheme(),
  home: Scaffold(
    body: Center(
      child: SizedBox.fromSize(size: size, child: child),
    ),
  ),
);

WaveformData wave() {
  final len = 150 * 60;
  return WaveformData(
    trackId: 1,
    peaksPerSecond: 150,
    low: Uint8List.fromList(List.generate(len, (i) => (i * 7) % 255)),
    mid: Uint8List.fromList(List.generate(len, (i) => (i * 3) % 200)),
    high: Uint8List.fromList(List.generate(len, (i) => (i * 5) % 120)),
    beats: Float64List.fromList(List.generate(120, (i) => i * 0.5)),
    downbeats: Float64List.fromList(List.generate(30, (i) => i * 2.0)),
    durationSecs: 60,
    bpm: 120,
    beatPeriod: 0.5,
    firstBeat: 0,
    vocal: Uint8List.fromList(List.generate(600, (i) => i >= 300 ? 220 : 0)),
    vocalRate: 10,
  );
}

void main() {
  testWidgets('preset bar highlights the selection and reports taps', (tester) async {
    TransitionPreset? tapped;
    await tester.pumpWidget(
      host(
        PresetSelectorBar(selected: TransitionPreset.custom, onSelected: (p) => tapped = p),
        size: const Size(600, 120),
      ),
    );
    expect(find.text('Presets'), findsOneWidget);
    for (final label in ['Custom', '✦ Auto', 'Fade', 'Rise']) {
      expect(find.text(label), findsOneWidget);
    }
    final customText = tester.widget<Text>(find.text('Custom'));
    expect(customText.style?.color, DjxColors.background);
    expect(customText.style?.fontWeight, FontWeight.w800);
    await tester.tap(find.text('Rise'));
    expect(tapped, TransitionPreset.rise);
  });

  testWidgets('transition badge shows bars and preset and is tappable', (tester) async {
    var taps = 0;
    await tester.pumpWidget(
      host(
        TransitionBadge(bars: 8, preset: TransitionPreset.auto, keyScore: 90, onTap: () => taps++),
        size: const Size(400, 40),
      ),
    );
    expect(find.text('8 bars • Auto'), findsOneWidget);
    await tester.tap(find.text('8 bars • Auto'));
    expect(taps, 1);
  });

  testWidgets('camelot badge renders its code', (tester) async {
    await tester.pumpWidget(host(const CamelotBadge('3B'), size: const Size(100, 40)));
    expect(find.text('3B'), findsOneWidget);
  });

  group('mix-out', () {
    // 120 bpm: beat i at 0.1 + i * 0.5 s; downbeat phase 1; phrases of 8 bars from bar 3.
    const grid = MixOutGrid(
      firstBeat: 0.1,
      period: 0.5,
      downbeatPhase: 1,
      phraseBars: 8,
      phraseOffset: 3,
      minBeat: 0,
      maxBeat: 100,
    );

    test('snaps to phrase lines, or to bars without them', () {
      expect(grid.phraseLines().toList(), [13, 45, 77]);
      expect(grid.snap(grid.secsOf(40), phrases: true), 45);
      expect(grid.snap(grid.secsOf(20), phrases: true), 13);
      expect(grid.snap(grid.secsOf(40), phrases: false), 41, reason: 'nearest downbeat');
      expect(grid.snap(grid.secsOf(500), phrases: false), 97, reason: 'last downbeat in range');
      expect(grid.snap(-5, phrases: false), 1, reason: 'first downbeat in range');
      expect(grid.barOf(13), 4);
      const plain = MixOutGrid(
        firstBeat: 0.1,
        period: 0.5,
        downbeatPhase: 1,
        phraseBars: 0,
        phraseOffset: 0,
        minBeat: 0,
        maxBeat: 100,
      );
      expect(plain.snap(plain.secsOf(40), phrases: true), 41, reason: 'no phrase grid: bars');
    });

    testWidgets('dragging the window moves the mix-out along phrase lines', (tester) async {
      final changes = <int>[];
      int? committed;
      var auto = 0;
      Future<void> pumpStrip({required bool fixed}) => tester.pumpWidget(
        host(
          MixOutOverview(
            wave: wave(),
            duration: 60,
            grid: grid,
            cueBeat: 77,
            autoBeat: 77,
            fixed: fixed,
            overlapBeats: 16,
            snapToPhrases: true,
            onChanged: changes.add,
            onCommit: (b) => committed = b,
            onAuto: () => auto++,
          ),
          size: const Size(600, 80),
        ),
      );
      await pumpStrip(fixed: false);
      expect(find.textContaining('bar 20 · phrase'), findsOneWidget);
      expect(find.text('Auto'), findsOneWidget, reason: 'Auto owns the cue');
      final strip = find.bySemanticsLabel('Mix-out point');
      final box = tester.getRect(strip);
      // Grab the window (starts at 38.6 s of 60) and drag left by ~16 s: two phrase lines back.
      final start = Offset(box.left + 38.6 / 60 * box.width + 6, box.center.dy);
      await tester.dragFrom(start, Offset(-16 / 60 * box.width, 0));
      await tester.pump();
      expect(changes, isNotEmpty);
      expect(changes.every((b) => [13, 45, 77].contains(b)), isTrue, reason: 'only phrase lines: $changes');
      expect(committed, 45);
      await pumpStrip(fixed: true);
      await tester.tap(find.text('Auto'));
      expect(auto, 1);
    });
  });

  testWidgets('vocal status says whether the voices overlap', (tester) async {
    await tester.pumpWidget(host(const VocalStatus(clashBars: 0, avoided: true), size: const Size(300, 40)));
    expect(find.text('Vocals kept apart'), findsOneWidget);
    await tester.pumpWidget(host(const VocalStatus(clashBars: 2, avoided: false), size: const Size(300, 40)));
    expect(find.text('Vocals overlap 2 bars'), findsOneWidget);
  });

  testWidgets('phrase status follows the slip', (tester) async {
    Future<void> show(int offset) =>
        tester.pumpWidget(host(PhraseStatus(phraseBeats: 32, offsetBeats: offset), size: const Size(300, 40)));
    await show(0);
    expect(find.text('Phrase-aligned'), findsOneWidget);
    await show(32);
    expect(find.text('Phrase-aligned'), findsOneWidget);
    await show(2);
    expect(find.text('Off phrase by 2 beats'), findsOneWidget);
    await show(-1);
    expect(find.text('Off phrase by 1 beat'), findsOneWidget);
    await show(30);
    expect(find.text('Off phrase by 2 beats'), findsOneWidget);
  });

  test('viewport maps beats and pixels both ways', () {
    final vp = EditorViewport.forOverlap(32);
    expect(vp.beatStart, -4);
    expect(vp.beatEnd, 36);
    expect(vp.xToBeat(vp.beatToX(12.5, 800), 800), closeTo(12.5, 1e-9));
    final fine = EditorViewport.forOverlap(32, fine: true);
    expect(fine.beatToX(0, 800), 0);
    expect(fine.beatToX(32, 800), 800);
  });

  testWidgets('waveform and playhead painters render real data', (tester) async {
    final beat = ValueNotifier<double>(3);
    final vp = EditorViewport.forOverlap(32);
    await tester.pumpWidget(
      host(
        Stack(
          children: [
            Positioned.fill(
              child: CustomPaint(
                painter: StackedWaveformPainter(
                  viewport: vp,
                  beats: 32,
                  outgoing: WaveformLane(data: wave(), cueSecs: 20, secsPerBeat: 0.5),
                  incoming: WaveformLane(data: wave(), cueSecs: 0.2, secsPerBeat: 0.5),
                ),
              ),
            ),
            Positioned.fill(
              child: CustomPaint(
                painter: PlayheadPainter(beat: beat, viewport: vp),
              ),
            ),
          ],
        ),
      ),
    );
    beat.value = 10;
    await tester.pump();
    expect(tester.takeException(), isNull);
  });

  group('automation curve layer', () {
    const size = Size(800, 400);
    final vp = EditorViewport.forOverlap(32, fine: true);

    Future<({TransitionDraft draft, List<double> seeks, List<int> slips, List<int> zooms})> pump(
      WidgetTester tester, {
      bool stepMode = false,
    }) async {
      final d = draft();
      final seeks = <double>[];
      final slips = <int>[];
      final zooms = <int>[];
      await tester.pumpWidget(
        host(
          StatefulBuilder(
            builder: (context, setState) {
              return AutomationCurveLayer(
                draft: d,
                revision: 0,
                viewport: vp,
                focus: CurveFocus.volume,
                snapToGrid: true,
                stepMode: stepMode,
                fineMode: false,
                onCurvesChanged: () {},
                onCurvesCommitted: () {},
                onSeek: seeks.add,
                onSlip: (o) {
                  slips.add(o);
                  d.offsetBeats = o;
                },
                onSlipEnd: () {},
                onZoomStep: zooms.add,
              );
            },
          ),
          size: size,
        ),
      );
      return (draft: d, seeks: seeks, slips: slips, zooms: zooms);
    }

    Offset origin(WidgetTester tester) => tester.getTopLeft(find.byType(AutomationCurveLayer));

    testWidgets('tapping a curve segment inserts a beat-snapped node', (tester) async {
      final r = await pump(tester);
      final g = CurveGeometry(draft: r.draft, viewport: vp, size: size, focus: CurveFocus.volume);
      // Outgoing volume ramps 1 -> 0; tap on the line at ~beat 8.2.
      final x = vp.beatToX(8.2, size.width);
      final y = g.layout.topLane.top + (1 - (1 - 8.2 / 32)) * g.layout.topLane.height;
      await tester.tapAt(origin(tester) + Offset(x, y));
      await tester.pump();
      final nodes = r.draft.nodes(DeckSide.outgoing, CurveLane.volume);
      expect(nodes.length, 3);
      expect(nodes[1].x * 32, closeTo(8, 1e-9), reason: 'snapped to beat 8');
      expect(r.draft.preset, TransitionPreset.custom);
    });

    testWidgets('dragging a node moves it', (tester) async {
      final r = await pump(tester);
      r.draft.insertNode(DeckSide.incoming, CurveLane.volume, 0.5);
      await tester.pump();
      final g = CurveGeometry(draft: r.draft, viewport: vp, size: size, focus: CurveFocus.volume);
      final start = g.nodeOffset(DeckSide.incoming, r.draft.nodes(DeckSide.incoming, CurveLane.volume)[1]);
      await tester.dragFrom(origin(tester) + start, const Offset(0, 40));
      await tester.pump();
      final moved = r.draft.nodes(DeckSide.incoming, CurveLane.volume)[1];
      expect(moved.y, lessThan(0.5));
      expect(moved.x, closeTo(0.5, 1e-9));
    });

    testWidgets('step mode toggles a segment instead of inserting', (tester) async {
      final r = await pump(tester, stepMode: true);
      final g = CurveGeometry(draft: r.draft, viewport: vp, size: size, focus: CurveFocus.volume);
      final x = vp.beatToX(16, size.width);
      final y = g.layout.topLane.top + 0.5 * g.layout.topLane.height;
      await tester.tapAt(origin(tester) + Offset(x, y));
      await tester.pump();
      final nodes = r.draft.nodes(DeckSide.outgoing, CurveLane.volume);
      expect(nodes.length, 2);
      expect(nodes.first.step, isTrue);
    });

    testWidgets('dragging the incoming waveform slips it by whole beats', (tester) async {
      final r = await pump(tester);
      final g = CurveGeometry(draft: r.draft, viewport: vp, size: size, focus: CurveFocus.volume);
      // Start away from the curve line, inside the bottom lane.
      final start = Offset(vp.beatToX(2, size.width), g.layout.bottomLane.top + 6);
      final pxPerBeat = vp.pxPerBeat(size.width);
      await tester.dragFrom(origin(tester) + start, Offset(pxPerBeat * 3 + 2, 0));
      await tester.pump();
      expect(r.slips, isNotEmpty);
      expect(r.slips.last, 3);
    });

    Future<void> pinch(WidgetTester tester, double fromGap, double toGap) async {
      final c = tester.getCenter(find.byType(AutomationCurveLayer));
      final a = await tester.startGesture(c - Offset(fromGap / 2, 0), pointer: 7);
      final b = await tester.startGesture(c + Offset(fromGap / 2, 0), pointer: 8);
      await tester.pump();
      const steps = 12;
      for (var i = 1; i <= steps; i++) {
        final gap = fromGap + (toGap - fromGap) * i / steps;
        await a.moveTo(c - Offset(gap / 2, 0));
        await b.moveTo(c + Offset(gap / 2, 0));
        await tester.pump();
      }
      // Lift one finger, then drag the other: must not turn into a scrub or slip.
      await a.up();
      await b.moveBy(const Offset(60, 0));
      await b.up();
      await tester.pump(const Duration(milliseconds: 400));
    }

    testWidgets('spreading two fingers steps the bars up, level by level', (tester) async {
      final r = await pump(tester);
      await pinch(tester, 100, 300); // 3x, minus the recogniser's slop: three or four steps
      expect(r.zooms, everyElement(1));
      expect(r.zooms.length, inInclusiveRange(3, 4));
      expect(r.seeks, isEmpty, reason: 'the last finger up does not scrub');
      expect(r.slips, isEmpty);
    });

    testWidgets('pinching in steps the bars down', (tester) async {
      final r = await pump(tester);
      await pinch(tester, 300, 140); // 0.47x: one or two steps down
      expect(r.zooms, everyElement(-1));
      expect(r.zooms.length, inInclusiveRange(1, 2));
    });

    testWidgets('ctrl + wheel zooms on desktop', (tester) async {
      final r = await pump(tester);
      final pointer = TestPointer(1, PointerDeviceKind.mouse);
      final c = tester.getCenter(find.byType(AutomationCurveLayer));
      await tester.sendEventToBinding(pointer.hover(c));
      await tester.sendEventToBinding(pointer.scroll(const Offset(0, -120)));
      expect(r.zooms, isEmpty, reason: 'plain wheel is ignored');
      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendEventToBinding(pointer.scroll(const Offset(0, -120)));
      await tester.sendEventToBinding(pointer.scroll(const Offset(0, 120)));
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      expect(r.zooms, [1, -1]);
    });

    testWidgets('tapping empty space seeks', (tester) async {
      final r = await pump(tester);
      final g = CurveGeometry(draft: r.draft, viewport: vp, size: size, focus: CurveFocus.volume);
      await tester.tapAt(origin(tester) + Offset(vp.beatToX(20, size.width), g.layout.gapCenterY));
      await tester.pump(const Duration(milliseconds: 400));
      expect(r.seeks.single, closeTo(20, 0.1));
    });
  });
}
