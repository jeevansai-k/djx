import 'dart:async';
import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge.dart' show Int64List;
import 'package:material_ui/material_ui.dart';
import 'package:path_provider/path_provider.dart';
import 'package:permission_handler/permission_handler.dart';

import '../src/rust/api.dart' as djx;
import 'playback_clock.dart';

/// Import/analysis progress shown in the top bar.
@immutable
class ImportProgress {
  const ImportProgress({required this.phase, required this.done, required this.total, this.message = ''});
  final String phase;
  final int done;
  final int total;
  final String message;

  double? get fraction => total <= 0 ? null : (done / total).clamp(0.0, 1.0);
}

/// Offline export progress.
@immutable
class ExportProgress {
  const ExportProgress({
    required this.progress,
    this.done = false,
    this.audioPath,
    this.cuePath,
    this.error,
    this.loudnessLufs,
    this.normalizing = false,
  });
  final double progress;
  final bool done;
  final String? audioPath;
  final String? cuePath;
  final String? error;

  /// Integrated loudness of the written file, once done.
  final double? loudnessLufs;

  /// Two-pass export: the first half of the progress bar is the loudness measurement.
  final bool normalizing;
}

/// File extension written for an export format.
String exportExtension(djx.ExportFormat f) => switch (f) {
  djx.ExportFormat.wav => 'wav',
  djx.ExportFormat.flac => 'flac',
  djx.ExportFormat.mp3 => 'mp3',
  djx.ExportFormat.opus => 'opus',
};

/// App state: library, playlists, playback and long-running jobs. All heavy lifting is in Rust.
class DjxController extends ChangeNotifier {
  DjxController({this.dataDirOverride});

  /// Library location for tests/portable setups; defaults to the platform app-support folder.
  final String? dataDirOverride;

  bool ready = false;
  String? fatalError;
  String dataDir = '';
  List<String> supportedExtensions = const [];
  djx.EngineInfo? engine;

  List<djx.TrackInfo> tracks = [];
  List<djx.PlaylistInfo> playlists = [];

  /// `null` shows the library.
  int? selectedPlaylistId;
  djx.PlaylistDetail? detail;

  final ValueNotifier<djx.PlaybackState?> playback = ValueNotifier(null);

  /// Smoothed, display-rate playback position (see [PlaybackClock]).
  final PlaybackClock clock = PlaybackClock();

  // Optimistic play/pause: the UI flips instantly and stale engine reports are ignored briefly.
  bool? _expectPlaying;
  double _expectUntil = 0;
  final ValueNotifier<ImportProgress?> importProgress = ValueNotifier(null);
  final ValueNotifier<ExportProgress?> exportProgress = ValueNotifier(null);

  final StreamController<String> _messages = StreamController.broadcast();
  Stream<String> get messages => _messages.stream;

  final Map<int, Future<djx.WaveformData>> _waveforms = {};
  StreamSubscription<djx.PlaybackState>? _playbackSub;
  StreamSubscription<djx.ExportEvent>? _exportSub;
  Timer? _refreshTimer;
  bool _disposed = false;

  void _notify() {
    if (!_disposed) notifyListeners();
  }

  void toast(String message) {
    if (!_messages.isClosed) _messages.add(message);
  }

  Future<void> init() async {
    try {
      dataDir = dataDirOverride ?? '${(await getApplicationSupportDirectory()).path}${Platform.pathSeparator}djx';
      await djx.initDjx(dataDir: dataDir);
      supportedExtensions = djx.supportedExtensions();
      _playbackSub = djx.playbackEvents().listen(_onPlayback);
      await refreshLibrary();
      if (playlists.isNotEmpty) await selectPlaylist(playlists.first.id);
      ready = true;
      _notify();
      // Open the audio device in the background so the first Play is instant.
      unawaited(
        djx.engineInfo().then((info) {
          engine = info;
          if (!info.available) toast('Audio output unavailable: ${info.error ?? 'unknown error'}');
          _notify();
        }),
      );
    } catch (e) {
      fatalError = e.toString();
      ready = true;
      _notify();
    }
  }

  @override
  void dispose() {
    _disposed = true;
    djx.stopPlaybackEvents();
    _playbackSub?.cancel();
    _exportSub?.cancel();
    _refreshTimer?.cancel();
    _messages.close();
    playback.dispose();
    importProgress.dispose();
    exportProgress.dispose();
    super.dispose();
  }

  // ----------------------------------------------------------------------------------- library

  Future<void> refreshLibrary() async {
    tracks = await djx.listTracks();
    playlists = await djx.listPlaylists();
    if (selectedPlaylistId != null) {
      if (playlists.any((p) => p.id == selectedPlaylistId)) {
        detail = await djx.getPlaylist(playlistId: selectedPlaylistId!);
      } else {
        selectedPlaylistId = null;
        detail = null;
      }
    }
    _notify();
  }

  void _scheduleRefresh() {
    _refreshTimer ??= Timer(const Duration(milliseconds: 600), () {
      _refreshTimer = null;
      unawaited(refreshLibrary());
    });
  }

  djx.TrackInfo? trackById(int id) {
    for (final t in tracks) {
      if (t.id == id) return t;
    }
    for (final t in detail?.tracks ?? const <djx.TrackInfo>[]) {
      if (t.id == id) return t;
    }
    return null;
  }

  Future<djx.WaveformData> waveform(int trackId) {
    return _waveforms.putIfAbsent(trackId, () {
      final future = djx.getWaveform(trackId: trackId);
      // Failed loads are not cached, so a later analysis can succeed.
      future.then<void>(
        (_) {},
        onError: (Object _) {
          _waveforms.remove(trackId);
        },
      );
      return future;
    });
  }

  /// Pick individual audio files (multi-select).
  Future<void> pickAndImportFiles() async {
    final List<PlatformFile> files;
    try {
      files = await FilePicker.pickFiles(
        dialogTitle: 'Add audio files',
        type: Platform.isAndroid ? FileType.audio : FileType.custom,
        allowedExtensions: Platform.isAndroid ? null : supportedExtensions,
      );
    } catch (e) {
      toast('Could not open the file picker: $e');
      return;
    }
    if (files.isEmpty) return;
    final paths = <String>[];
    for (final f in files) {
      final p = f.path;
      if (p != null) {
        paths.add(p);
      } else {
        final copied = await _copyIntoLibrary(f);
        if (copied != null) paths.add(copied);
      }
    }
    await importPaths(paths);
  }

  /// Pick a folder; it is scanned recursively.
  Future<void> pickAndImportFolder() async {
    if (Platform.isAndroid && !await _ensureAudioPermission()) {
      toast('Storage permission is needed to read a music folder');
      return;
    }
    final Uri? uri;
    try {
      uri = await FilePicker.pickDirectory(dialogTitle: 'Add music folder');
    } catch (e) {
      toast('Could not open the folder picker: $e');
      return;
    }
    if (uri == null) return;
    final path = uriToFilesystemPath(uri);
    if (path == null) {
      toast('That folder location cannot be read directly');
      return;
    }
    await importPaths([path]);
  }

  /// Content URIs (Android picker results) are copied into the app's library folder.
  Future<String?> _copyIntoLibrary(PlatformFile file) async {
    try {
      final dir = Directory('$dataDir${Platform.pathSeparator}imported');
      await dir.create(recursive: true);
      final target = File('${dir.path}${Platform.pathSeparator}${file.name}');
      if (!await target.exists()) {
        final sink = target.openWrite();
        await sink.addStream(file.readAsByteStream());
        await sink.close();
      }
      return target.path;
    } catch (e) {
      toast('Could not read ${file.name}: $e');
      return null;
    }
  }

  Future<bool> _ensureAudioPermission() async {
    final audio = await Permission.audio.request();
    if (audio.isGranted) return true;
    final storage = await Permission.storage.request();
    return storage.isGranted;
  }

  /// Import files/folders, analyse them, and (when a playlist is open) append them to it.
  Future<void> importPaths(List<String> paths) async {
    if (paths.isEmpty) return;
    final targetPlaylist = selectedPlaylistId;
    final imported = <int>[];
    importProgress.value = const ImportProgress(phase: 'Scanning', done: 0, total: 0);
    final completer = Completer<void>();
    djx
        .importPaths(paths: paths)
        .listen(
          (e) {
            switch (e.kind) {
              case djx.ImportEventKind.scanning:
                importProgress.value = ImportProgress(phase: 'Scanning', done: 0, total: e.total, message: e.message);
              case djx.ImportEventKind.added:
                if (e.trackId >= 0) imported.add(e.trackId);
                importProgress.value = ImportProgress(
                  phase: 'Reading tags',
                  done: e.done,
                  total: e.total,
                  message: e.message,
                );
                _scheduleRefresh();
              case djx.ImportEventKind.analyzing:
                importProgress.value = ImportProgress(
                  phase: 'Analysing',
                  done: e.done,
                  total: e.total,
                  message: _fileName(e.path),
                );
              case djx.ImportEventKind.analyzed:
                importProgress.value = ImportProgress(
                  phase: 'Analysing',
                  done: e.done,
                  total: e.total,
                  message: _fileName(e.path),
                );
                _waveforms.remove(e.trackId);
                _scheduleRefresh();
              case djx.ImportEventKind.failed:
                toast('${_fileName(e.path)}: ${e.message}');
                _scheduleRefresh();
              case djx.ImportEventKind.done:
                break;
            }
          },
          onError: (Object e) {
            toast('Import failed: $e');
            if (!completer.isCompleted) completer.complete();
          },
          onDone: () {
            if (!completer.isCompleted) completer.complete();
          },
        );
    await completer.future;
    importProgress.value = null;
    if (targetPlaylist != null && imported.isNotEmpty) {
      try {
        await djx.addTracksToPlaylist(playlistId: targetPlaylist, trackIds: Int64List.fromList(imported));
      } catch (e) {
        toast('Could not add tracks to the playlist: $e');
      }
    }
    await refreshLibrary();
    if (imported.isNotEmpty) toast('Imported ${imported.length} track${imported.length == 1 ? '' : 's'}');
  }

  Future<void> reanalyze(int trackId) async {
    _waveforms.remove(trackId);
    await for (final _ in djx.reanalyzeTrack(trackId: trackId)) {}
    await refreshLibrary();
  }

  Future<void> removeFromLibrary(int trackId) async {
    await djx.removeTrack(trackId: trackId);
    _waveforms.remove(trackId);
    await refreshLibrary();
  }

  // --------------------------------------------------------------------------------- playlists

  Future<void> selectPlaylist(int? id) async {
    selectedPlaylistId = id;
    detail = id == null ? null : await djx.getPlaylist(playlistId: id);
    _notify();
  }

  Future<void> refreshDetail() async {
    final id = selectedPlaylistId;
    if (id == null) return;
    detail = await djx.getPlaylist(playlistId: id);
    playlists = await djx.listPlaylists();
    _notify();
  }

  Future<void> createPlaylist(String name) async {
    final p = await djx.createPlaylist(name: name);
    playlists = await djx.listPlaylists();
    await selectPlaylist(p.id);
  }

  Future<void> renamePlaylist(int id, String name) async {
    await djx.renamePlaylist(playlistId: id, name: name);
    await refreshLibrary();
  }

  Future<void> deletePlaylist(int id) async {
    if (playback.value?.playlistId == id) djx.playbackStop();
    await djx.deletePlaylist(playlistId: id);
    if (selectedPlaylistId == id) selectedPlaylistId = null;
    await refreshLibrary();
    if (selectedPlaylistId == null && playlists.isNotEmpty) await selectPlaylist(playlists.first.id);
  }

  Future<void> addToPlaylist(int playlistId, List<int> trackIds) async {
    final d = await djx.addTracksToPlaylist(playlistId: playlistId, trackIds: Int64List.fromList(trackIds));
    if (playlistId == selectedPlaylistId) detail = d;
    playlists = await djx.listPlaylists();
    _notify();
  }

  Future<void> removeAt(int position) async {
    final id = selectedPlaylistId;
    if (id == null) return;
    detail = await djx.removeFromPlaylist(playlistId: id, position: position);
    playlists = await djx.listPlaylists();
    _notify();
  }

  Future<void> move(int from, int to) async {
    final id = selectedPlaylistId;
    if (id == null || from == to) return;
    // Optimistic reorder for a snappy drag.
    final d = detail;
    if (d != null) {
      final list = List<djx.TrackInfo>.of(d.tracks);
      list.insert(to, list.removeAt(from));
      final trims = List<djx.TrimRange>.of(d.trims);
      if (trims.length == d.tracks.length) trims.insert(to, trims.removeAt(from));
      detail = djx.PlaylistDetail(
        info: d.info,
        tracks: list,
        trims: trims,
        transitions: const [],
        mixDurationSecs: d.mixDurationSecs,
        flowScore: d.flowScore,
      );
      _notify();
    }
    detail = await djx.moveInPlaylist(playlistId: id, from: from, to: to);
    _notify();
  }

  Future<void> setMixEnabled(bool enabled) async {
    final id = selectedPlaylistId;
    if (id == null) return;
    detail = await djx.setMixEnabled(playlistId: id, enabled: enabled);
    _notify();
  }

  // ---------------------------------------------------------------------------- artwork & trims

  /// Pick an image file as the playlist artwork.
  Future<void> changePlaylistCover() async {
    final id = selectedPlaylistId;
    if (id == null) return;
    final List<PlatformFile> files;
    try {
      files = await FilePicker.pickFiles(dialogTitle: 'Choose playlist artwork', type: FileType.image);
    } catch (e) {
      toast('Could not open the file picker: $e');
      return;
    }
    if (files.isEmpty) return;
    final path = files.first.path ?? await _copyIntoLibrary(files.first);
    if (path == null) return;
    try {
      detail = await djx.setPlaylistCover(playlistId: id, imagePath: path);
      playlists = await djx.listPlaylists();
      _notify();
    } catch (e) {
      toast('$e');
    }
  }

  /// Back to the automatic mosaic of the first songs' covers.
  Future<void> resetPlaylistCover() async {
    final id = selectedPlaylistId;
    if (id == null) return;
    detail = await djx.clearPlaylistCover(playlistId: id);
    playlists = await djx.listPlaylists();
    _notify();
  }

  Future<bool> setTrim(int trackId, double start, double end) async {
    final id = selectedPlaylistId;
    if (id == null) return false;
    try {
      detail = await djx.setTrim(playlistId: id, trackId: trackId, startSecs: start, endSecs: end);
      _notify();
      return true;
    } catch (e) {
      toast('$e');
      return false;
    }
  }

  Future<void> clearTrim(int trackId) async {
    final id = selectedPlaylistId;
    if (id == null) return;
    detail = await djx.clearTrim(playlistId: id, trackId: trackId);
    _notify();
  }

  Future<void> previewRange(int trackId, double start, double end) async {
    try {
      clock.jump(mixSeconds: 0);
      await djx.previewRange(trackId: trackId, startSecs: start, endSecs: end);
    } catch (e) {
      toast('$e');
    }
  }

  Future<void> smartReorder() async {
    final id = selectedPlaylistId;
    if (id == null) return;
    try {
      final r = await djx.smartReorderPlaylist(playlistId: id);
      detail = r.detail;
      _notify();
      if (r.changed) {
        final gain = r.scoreBefore <= 0 ? 0 : ((r.scoreAfter - r.scoreBefore) / r.scoreBefore * 100);
        toast('Smart Reorder: flow improved by ${gain.toStringAsFixed(0)}%');
      } else {
        toast('Already in the best harmonic order');
      }
    } catch (e) {
      toast('Smart Reorder failed: $e');
    }
  }

  Future<void> undoReorder() async {
    final id = selectedPlaylistId;
    if (id == null) return;
    detail = await djx.undoSmartReorder(playlistId: id);
    _notify();
  }

  // ---------------------------------------------------------------------------------- playback

  static djx.PlaybackState _withPlaying(djx.PlaybackState s, bool playing) => djx.PlaybackState(
    mode: s.mode,
    playing: playing,
    buffering: s.buffering,
    finished: s.finished,
    playlistId: s.playlistId,
    transitionIndex: s.transitionIndex,
    overlapProgress: s.overlapProgress,
    trackIndex: s.trackIndex,
    trackId: s.trackId,
    trackPositionSecs: s.trackPositionSecs,
    trackDurationSecs: s.trackDurationSecs,
    mixPositionSecs: s.mixPositionSecs,
    mixDurationSecs: s.mixDurationSecs,
    error: s.error,
  );

  void _onPlayback(djx.PlaybackState s) {
    final previous = playback.value;
    final expect = _expectPlaying;
    if (expect != null) {
      if (s.playing == expect || s.error != null || clock.now > _expectUntil) {
        _expectPlaying = null;
      } else {
        // A report sent before the engine saw our command: keep the optimistic state.
        s = _withPlaying(s, expect);
      }
    }
    playback.value = s;
    clock.report(
      program: (
        s.mode,
        s.playlistId,
        s.transitionIndex < 0 ? -1 : (s.mode == djx.PlaybackMode.audition ? s.transitionIndex : 0),
      ),
      playing: s.playing && !s.buffering,
      mixSeconds: s.mixPositionSecs,
      overlapProgress: s.overlapProgress,
    );
    if (s.error != null && s.error != previous?.error) toast(s.error!);
  }

  void _expect(bool playing) {
    _expectPlaying = playing;
    _expectUntil = clock.now + 0.5;
    clock.setRunning(playing);
    final s = playback.value;
    if (s != null && s.mode != djx.PlaybackMode.idle) playback.value = _withPlaying(s, playing);
  }

  bool get isPlaying => playback.value?.playing ?? false;

  void play() {
    try {
      _expect(true);
      djx.playbackPlay();
    } catch (e) {
      toast('$e');
    }
  }

  void pause() {
    try {
      _expect(false);
      djx.playbackPause();
    } catch (e) {
      toast('$e');
    }
  }

  bool isPlayingPlaylist(int playlistId) {
    final s = playback.value;
    return s != null && s.mode == djx.PlaybackMode.playlist && s.playlistId == playlistId;
  }

  Future<void> playMix({int startIndex = 0}) async {
    final id = selectedPlaylistId;
    if (id == null) return;
    try {
      await djx.playPlaylist(playlistId: id, startIndex: startIndex);
    } catch (e) {
      toast('$e');
    }
  }

  void togglePlayback() {
    final s = playback.value;
    if (s == null || s.mode == djx.PlaybackMode.idle) return;
    if (s.playing) {
      pause();
    } else {
      play();
    }
  }

  void stopPlayback() {
    try {
      djx.playbackStop();
    } catch (e) {
      toast('$e');
    }
  }

  /// Next (`1`) or previous (`-1`) song of the playing mix.
  void skip(int delta) {
    try {
      djx.playbackSkip(delta: delta);
    } catch (e) {
      toast('$e');
    }
  }

  void seekMix(double seconds) {
    try {
      clock.jump(mixSeconds: seconds);
      djx.playbackSeekMix(seconds: seconds);
    } catch (e) {
      toast('$e');
    }
  }

  // ------------------------------------------------------------------------------------ export

  Future<String?> chooseExportFolder() async {
    if (Platform.isAndroid || Platform.isIOS) {
      final base = Platform.isAndroid ? await getExternalStorageDirectory() : null;
      final dir = Directory(
        '${(base ?? await getApplicationDocumentsDirectory()).path}${Platform.pathSeparator}DJX Mixes',
      );
      await dir.create(recursive: true);
      return dir.path;
    }
    final uri = await FilePicker.pickDirectory(dialogTitle: 'Export mix to folder');
    return uri == null ? null : uriToFilesystemPath(uri);
  }

  Future<void> exportMix({
    required String folder,
    required djx.ExportFormat format,
    required int sampleRate,
    required djx.ExportMetadata metadata,
    bool normalizeLoudness = false,
  }) async {
    final d = detail;
    if (d == null) return;
    final ext = exportExtension(format);
    final name = d.info.name.replaceAll(RegExp(r'[\\/:*?"<>|]+'), '_').trim();
    final path = '$folder${Platform.pathSeparator}${name.isEmpty ? 'DJX Mix' : name}.$ext';
    exportProgress.value = ExportProgress(progress: 0, normalizing: normalizeLoudness);
    await _exportSub?.cancel();
    _exportSub = djx
        .exportMix(
          playlistId: d.info.id,
          outputPath: path,
          format: format,
          sampleRate: sampleRate,
          normalizeLoudness: normalizeLoudness,
          metadata: metadata,
        )
        .listen((e) {
          exportProgress.value = ExportProgress(
            progress: e.progress,
            done: e.done,
            audioPath: e.audioPath,
            cuePath: e.cuePath,
            error: e.error,
            loudnessLufs: e.loudnessLufs,
            normalizing: normalizeLoudness,
          );
        }, onError: (Object e) => exportProgress.value = ExportProgress(progress: 0, done: true, error: '$e'));
  }

  void cancelExport() => djx.cancelExport();

  void clearExport() => exportProgress.value = null;
}

String _fileName(String path) {
  final i = path.lastIndexOf(RegExp(r'[\\/]'));
  return i < 0 ? path : path.substring(i + 1);
}

/// Convert a picker URI to a filesystem path. Android SAF tree URIs on primary/SD storage are
/// mapped to their mount paths (`content://…/tree/primary%3AMusic` → `/storage/emulated/0/Music`).
String? uriToFilesystemPath(Uri uri) {
  if (uri.scheme == 'file') return uri.toFilePath();
  if (uri.scheme == 'content') {
    final segments = uri.pathSegments;
    final treeIndex = segments.indexOf('tree');
    final docId = treeIndex >= 0 && treeIndex + 1 < segments.length
        ? Uri.decodeComponent(segments[treeIndex + 1])
        : (segments.isNotEmpty ? Uri.decodeComponent(segments.last) : '');
    final colon = docId.indexOf(':');
    if (colon < 0) return null;
    final volume = docId.substring(0, colon);
    final rel = docId.substring(colon + 1);
    final root = volume == 'primary' ? '/storage/emulated/0' : '/storage/$volume';
    return rel.isEmpty ? root : '$root/$rel';
  }
  return null;
}
