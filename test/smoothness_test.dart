import 'package:djx/src/rust/api.dart';
import 'package:djx/state/playback_clock.dart';
import 'package:djx/widgets/playback_widgets.dart';
import 'package:djx/widgets/smooth_scroll.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

PlaybackState state({bool playing = true, int track = 1, int transition = -1, double mix = 0}) => PlaybackState(
  mode: PlaybackMode.playlist,
  playing: playing,
  buffering: false,
  finished: false,
  playlistId: 1,
  transitionIndex: transition,
  overlapProgress: 0,
  trackIndex: 0,
  trackId: track,
  trackPositionSecs: 0,
  trackDurationSecs: 100,
  mixPositionSecs: mix,
  mixDurationSecs: 300,
);

void main() {
  group('PlaybackClock', () {
    late double t;
    late PlaybackClock clock;
    setUp(() {
      t = 1000;
      clock = PlaybackClock(now: () => DateTime.fromMicrosecondsSinceEpoch((t * 1e6).round()));
    });

    test('glides at real time between reports and absorbs jitter', () {
      clock.report(program: 'p', playing: true, mixSeconds: 10, overlapProgress: 0);
      t += 0.010;
      expect(clock.mixSeconds, closeTo(10.010, 1e-9));
      // A report 20 ms late (audio buffer jitter) only nudges the model.
      clock.report(program: 'p', playing: true, mixSeconds: 9.990, overlapProgress: 0);
      expect(clock.mixSeconds, closeTo(10.010 - 0.02 * PlaybackClock.gain, 1e-9));
      // Monotonic while playing.
      var last = clock.mixSeconds;
      for (var i = 0; i < 20; i++) {
        t += 0.008;
        if (i.isEven) clock.report(program: 'p', playing: true, mixSeconds: last + 0.004 * (i % 3), overlapProgress: 0);
        expect(clock.mixSeconds, greaterThanOrEqualTo(last - 0.003));
        last = clock.mixSeconds;
      }
    });

    test('snaps on seeks and program changes, freezes when paused', () {
      clock.report(program: 'p', playing: true, mixSeconds: 10, overlapProgress: 0);
      clock.report(program: 'p', playing: true, mixSeconds: 50, overlapProgress: 0);
      expect(clock.mixSeconds, 50);
      clock.report(program: 'q', playing: true, mixSeconds: 3, overlapProgress: 0);
      expect(clock.mixSeconds, 3);
      clock.setRunning(false);
      final frozen = clock.mixSeconds;
      t += 1;
      expect(clock.mixSeconds, frozen);
      clock.setRunning(true);
      t += 0.1;
      expect(clock.mixSeconds, closeTo(frozen + 0.1, 1e-9));
      clock.jump(mixSeconds: 120);
      expect(clock.mixSeconds, closeTo(120, 1e-9));
    });

    test('extrapolation is bounded when reports stop', () {
      clock.report(program: 'p', playing: true, mixSeconds: 10, overlapProgress: 0);
      t += 5;
      expect(clock.mixSeconds, closeTo(10 + PlaybackClock.maxExtrapolation, 1e-9));
    });

    test('overlap progress loops smoothly across the audition wrap', () {
      clock.overlapRate = 0.5;
      clock.report(program: 'a', playing: true, mixSeconds: 0, overlapProgress: 0.95);
      t += 0.08;
      expect(clock.overlapProgress, closeTo(0.99, 1e-9));
      t += 0.04;
      // Model wrapped on its own; the report after the wrap agrees.
      expect(clock.overlapProgress, closeTo(0.01, 1e-9));
      clock.report(program: 'a', playing: true, mixSeconds: 0, overlapProgress: 0.012);
      expect(clock.overlapProgress, closeTo(0.01 + 0.002 * PlaybackClock.gain, 1e-6));
    });
  });

  testWidgets('Lenis controller eases wheel scrolling over several frames', (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.linux;
    final controller = LenisScrollController();
    await tester.pumpWidget(
      MaterialApp(
        home: ListView.builder(
          controller: controller,
          itemCount: 200,
          itemExtent: 50,
          itemBuilder: (_, i) => Text('row $i'),
        ),
      ),
    );
    final pointer = TestPointer(1, PointerDeviceKind.mouse);
    final center = tester.getCenter(find.byType(ListView));
    await tester.sendEventToBinding(pointer.hover(center));
    await tester.sendEventToBinding(pointer.scroll(const Offset(0, 300)));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 16));
    final first = controller.offset;
    expect(first, greaterThan(0));
    expect(first, lessThan(120), reason: 'eases instead of jumping');
    // A second notch extends the same glide.
    await tester.sendEventToBinding(pointer.scroll(const Offset(0, 300)));
    var previous = controller.offset;
    for (var i = 0; i < 120; i++) {
      await tester.pump(const Duration(milliseconds: 16));
      expect(controller.offset, greaterThanOrEqualTo(previous));
      previous = controller.offset;
    }
    expect(controller.offset, closeTo(600, 0.6));
    // A drag takes over immediately.
    await tester.sendEventToBinding(pointer.scroll(const Offset(0, 500)));
    await tester.pump(const Duration(milliseconds: 16));
    await tester.drag(find.byType(ListView), const Offset(0, 200));
    await tester.pumpAndSettle();
    expect(controller.offset, lessThan(700));
    debugDefaultTargetPlatformOverride = null;
  });

  testWidgets('PlaybackSelect rebuilds only when the selection changes', (tester) async {
    final playback = ValueNotifier<PlaybackState?>(state(mix: 0));
    var builds = 0;
    await tester.pumpWidget(
      Directionality(
        textDirection: TextDirection.ltr,
        child: PlaybackSelect<(int, bool)>(
          listenable: playback,
          select: (s) => (s?.trackId ?? -1, s?.playing ?? false),
          builder: (context, v) {
            builds++;
            return Text('${v.$1}');
          },
        ),
      ),
    );
    for (var i = 1; i <= 30; i++) {
      playback.value = state(mix: i * 0.016);
      await tester.pump();
    }
    expect(builds, 1, reason: 'position-only reports must not rebuild');
    playback.value = state(track: 2);
    await tester.pump();
    expect(builds, 2);
    expect(find.text('2'), findsOneWidget);
  });
}
