import 'dart:io';

import 'package:audio_service/audio_service.dart';
import 'package:permission_handler/permission_handler.dart';

import '../src/rust/api.dart' as djx;
import 'djx_controller.dart';

/// Bridges DJX playback to the OS media session: the Android media notification (shade + lock
/// screen + Bluetooth/headset buttons) and, where audio_service supports it, iOS/macOS controls.
///
/// The Rust engine stays the source of truth; this only mirrors its state and forwards the
/// system's play/pause/seek/skip requests to [DjxController].
class DjxAudioHandler extends BaseAudioHandler with SeekHandler {
  DjxAudioHandler(this._c) {
    _c.playback.addListener(_sync);
    _sync();
  }

  final DjxController _c;

  // What was last pushed, to avoid spamming the system with identical updates.
  Object? _lastKey;
  double _lastPos = 0;
  DateTime _lastAt = DateTime.fromMillisecondsSinceEpoch(0);
  bool _lastPlaying = false;
  bool _askedNotifications = false;

  static bool get supported => Platform.isAndroid || Platform.isIOS || Platform.isMacOS;

  /// Start the media session (no-op on platforms audio_service does not cover).
  static Future<DjxAudioHandler?> start(DjxController controller) async {
    if (!supported) return null;
    return AudioService.init(
      builder: () => DjxAudioHandler(controller),
      config: const AudioServiceConfig(
        androidNotificationChannelId: 'dev.djx.djx.playback',
        androidNotificationChannelName: 'Playback',
        androidNotificationChannelDescription: 'Mix playback controls',
        androidNotificationIcon: 'drawable/ic_stat_djx',
        // Keep the foreground service while paused so resuming from the notification works on
        // Android 12+ without a background-start exception.
        androidStopForegroundOnPause: false,
      ),
    );
  }

  MediaItem? _itemFor(djx.PlaybackState s) {
    if (s.mode == djx.PlaybackMode.idle) return null;
    final track = _c.trackById(s.trackId);
    if (s.mode == djx.PlaybackMode.audition) {
      final d = _c.detail;
      final i = s.transitionIndex;
      final from = d != null && i >= 0 && i < d.tracks.length ? d.tracks[i].title : track?.title;
      final to = d != null && i >= 0 && i + 1 < d.tracks.length ? d.tracks[i + 1].title : null;
      return MediaItem(
        id: 'djx-audition-${s.playlistId}-$i',
        title: to == null ? 'Transition preview' : '$from → $to',
        artist: 'Transition preview',
        album: 'DJX',
        artUri: track?.coverPath == null ? null : Uri.file(track!.coverPath!),
      );
    }
    String album = 'DJX';
    if (s.playlistId < 0) {
      album = 'Trim preview';
    } else {
      for (final p in _c.playlists) {
        if (p.id == s.playlistId) album = p.name;
      }
    }
    return MediaItem(
      id: 'djx-${s.playlistId}-${s.trackId}',
      title: track?.title ?? 'DJX',
      artist: (track?.artist.isEmpty ?? true) ? null : track!.artist,
      album: album,
      duration: Duration(milliseconds: (s.mixDurationSecs * 1000).round()),
      artUri: track?.coverPath == null ? null : Uri.file(track!.coverPath!),
    );
  }

  void _sync() {
    final s = _c.playback.value;
    if (s == null || s.mode == djx.PlaybackMode.idle) {
      if (_lastKey != null) {
        _lastKey = null;
        mediaItem.add(null);
        playbackState.add(PlaybackState(processingState: AudioProcessingState.idle, playing: false));
      }
      return;
    }
    final item = _itemFor(s);
    if (item?.id != mediaItem.value?.id ||
        item?.duration != mediaItem.value?.duration ||
        item?.title != mediaItem.value?.title) {
      mediaItem.add(item);
    }

    // The system extrapolates position from (updatePosition, updateTime, speed); only push when
    // something changes or the reported position drifts away from that extrapolation.
    final now = DateTime.now();
    final expected = _lastPlaying ? _lastPos + now.difference(_lastAt).inMicroseconds / 1e6 : _lastPos;
    final key = (s.mode, s.playlistId, s.trackId, s.transitionIndex, s.playing, s.buffering, s.finished);
    if (key == _lastKey && (s.mixPositionSecs - expected).abs() < 1.0) return;
    _lastKey = key;
    _lastPos = s.mixPositionSecs;
    _lastAt = now;
    _lastPlaying = s.playing && !s.buffering;

    if (s.playing) _askForNotifications();
    final isMix = s.mode == djx.PlaybackMode.playlist && s.playlistId >= 0;
    playbackState.add(
      PlaybackState(
        controls: [
          if (isMix) MediaControl.skipToPrevious,
          s.playing ? MediaControl.pause : MediaControl.play,
          if (isMix) MediaControl.skipToNext,
          MediaControl.stop,
        ],
        androidCompactActionIndices: isMix ? const [0, 1, 2] : const [0, 1],
        systemActions: const {MediaAction.seek, MediaAction.playPause},
        processingState: s.finished
            ? AudioProcessingState.completed
            : (s.buffering ? AudioProcessingState.buffering : AudioProcessingState.ready),
        playing: s.playing,
        updatePosition: Duration(milliseconds: (s.mixPositionSecs * 1000).round()),
        updateTime: now,
        speed: 1.0,
      ),
    );
  }

  /// Android 13+ hides app notifications until POST_NOTIFICATIONS is granted; ask once, the
  /// first time something plays (the moment the controls become useful).
  void _askForNotifications() {
    if (_askedNotifications || !Platform.isAndroid) return;
    _askedNotifications = true;
    Permission.notification.status
        .then((st) {
          if (!st.isGranted && !st.isPermanentlyDenied) Permission.notification.request();
        })
        .catchError((Object _) {});
  }

  @override
  Future<void> play() async => _c.play();

  @override
  Future<void> pause() async => _c.pause();

  @override
  Future<void> stop() async {
    _c.stopPlayback();
    await super.stop();
  }

  @override
  Future<void> seek(Duration position) async => _c.seekMix(position.inMicroseconds / 1e6);

  @override
  Future<void> skipToNext() async => _c.skip(1);

  @override
  Future<void> skipToPrevious() async => _c.skip(-1);
}
