import 'package:djx/models/mix_models.dart';
import 'package:djx/src/rust/api.dart';
import 'package:djx/state/djx_controller.dart';
import 'package:flutter_test/flutter_test.dart';

CurveNode n(double x, double y, [bool step = false]) => CurveNode(x: x, y: y, step: step);

TransitionSpec spec({int bars = 8}) => TransitionSpec(
  bars: bars,
  preset: TransitionPreset.auto,
  incomingOffsetBeats: 0,
  outgoing: DeckCurves(volume: [n(0, 1), n(1, 0)], eq: [n(0, 1, true), n(0.5, 0), n(1, 0)], fx: []),
  incoming: DeckCurves(volume: [n(0, 0), n(1, 1)], eq: [n(0, 0, true), n(0.5, 1), n(1, 1)], fx: [n(0.3, 0.7)]),
);

void main() {
  group('evaluateCurve', () {
    test('linear ramps interpolate', () {
      expect(evaluateCurve([n(0, 1), n(1, 0)], 0.25, 0), closeTo(0.75, 1e-12));
    });

    test('step segments hold then jump (90-degree swap)', () {
      final c = [n(0, 1, true), n(0.5, 0), n(1, 0)];
      expect(evaluateCurve(c, 0.4999, 0), 1.0);
      expect(evaluateCurve(c, 0.5, 1), 0.0);
    });

    test('empty curve uses the fallback; values are clamped', () {
      expect(evaluateCurve(const [], 0.5, 0.42), 0.42);
      expect(evaluateCurve([n(0, 2), n(1, -1)], 0, 0), 1.0);
    });
  });

  group('normalizeCurve', () {
    test('sorts, clamps and spans 0..1', () {
      final out = normalizeCurve([n(0.8, 0.2), n(0.3, 1.4)], 1);
      expect(out.map((e) => e.x), [0, 0.3, 0.8, 1]);
      expect(out[1].y, 1.0);
      expect(normalizeCurve(const [], 0.5).map((e) => e.y), [0.5, 0.5]);
    });
  });

  group('TransitionDraft', () {
    test('round-trips through TransitionSpec', () {
      final d = TransitionDraft.fromSpec(spec());
      final s = d.toSpec();
      expect(s.bars, 8);
      expect(s.preset, TransitionPreset.auto);
      expect(s.outgoing.eq.first.step, isTrue);
      // Missing FX curve became a neutral flat line.
      expect(s.outgoing.fx.map((e) => e.y), [0.5, 0.5]);
      // Partial curve was extended to span the overlap.
      expect(s.incoming.fx.first.x, 0);
      expect(s.incoming.fx.last.x, 1);
    });

    test('editing marks the preset Custom', () {
      final d = TransitionDraft.fromSpec(spec());
      final i = d.insertNode(DeckSide.outgoing, CurveLane.volume, 0.25);
      expect(i, 1);
      expect(d.nodes(DeckSide.outgoing, CurveLane.volume)[1].y, closeTo(0.75, 1e-12));
      expect(d.preset, TransitionPreset.custom);
    });

    test('inserting inside a step keeps the shape', () {
      final d = TransitionDraft.fromSpec(spec());
      d.insertNode(DeckSide.outgoing, CurveLane.eq, 0.25);
      expect(d.valueAt(DeckSide.outgoing, CurveLane.eq, 0.4), 1.0);
      expect(d.valueAt(DeckSide.outgoing, CurveLane.eq, 0.5), 0.0);
    });

    test('moves are constrained between neighbours and end points stay pinned', () {
      final d = TransitionDraft.fromSpec(spec());
      d.moveNode(DeckSide.outgoing, CurveLane.eq, 1, 0.99, 0.3);
      final eq = d.nodes(DeckSide.outgoing, CurveLane.eq);
      expect(eq[1].x, lessThan(1.0));
      expect(eq[1].y, 0.3);
      d.moveNode(DeckSide.outgoing, CurveLane.eq, 0, 0.4, 0.8);
      expect(d.nodes(DeckSide.outgoing, CurveLane.eq)[0].x, 0);
      d.moveNode(DeckSide.incoming, CurveLane.volume, 1, 0.2, 1.5);
      expect(d.nodes(DeckSide.incoming, CurveLane.volume)[1].x, 1);
      expect(d.nodes(DeckSide.incoming, CurveLane.volume)[1].y, 1);
    });

    test('remove refuses end points; toggleStep flips a segment', () {
      final d = TransitionDraft.fromSpec(spec());
      expect(d.removeNode(DeckSide.outgoing, CurveLane.volume, 0), isFalse);
      expect(d.removeNode(DeckSide.outgoing, CurveLane.eq, 1), isTrue);
      expect(d.nodes(DeckSide.outgoing, CurveLane.eq).length, 2);
      d.toggleStep(DeckSide.outgoing, CurveLane.volume, 0);
      expect(d.valueAt(DeckSide.outgoing, CurveLane.volume, 0.9), 1.0);
    });

    test('copy is deep', () {
      final d = TransitionDraft.fromSpec(spec());
      final c = d.copy();
      d.insertNode(DeckSide.incoming, CurveLane.fx, 0.9);
      expect(c.nodes(DeckSide.incoming, CurveLane.fx).length, d.nodes(DeckSide.incoming, CurveLane.fx).length - 1);
    });
  });

  group('formatting', () {
    test('clock, bpm and badge labels', () {
      expect(formatClock(118.9), '1:58');
      expect(formatClock(267), '4:27');
      expect(formatBpm(154.01), '154 bpm');
      expect(formatBpm(122.5), '122.5 bpm');
      expect(transitionLabel(8, TransitionPreset.auto), '8 bars • Auto');
      expect(transitionLabel(16, TransitionPreset.custom), '16 bars • Custom');
    });
  });

  group('uriToFilesystemPath', () {
    test('file and Android tree URIs', () {
      expect(uriToFilesystemPath(Uri.file('/home/me/Music')), '/home/me/Music');
      expect(
        uriToFilesystemPath(Uri.parse('content://com.android.externalstorage.documents/tree/primary%3AMusic%2FHouse')),
        '/storage/emulated/0/Music/House',
      );
      expect(
        uriToFilesystemPath(Uri.parse('content://com.android.externalstorage.documents/tree/1A2B-3C4D%3ASets')),
        '/storage/1A2B-3C4D/Sets',
      );
      expect(uriToFilesystemPath(Uri.parse('https://example.com/x')), isNull);
    });
  });
}
