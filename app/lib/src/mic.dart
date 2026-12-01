// The phone's microphone for Record in the message box: a 16 kHz mono WAV in a temporary file,
// through the `record` plugin (the platform recorder). The platform asks for permission the
// first time (RECORD_AUDIO on Android, NSMicrophoneUsageDescription on iOS); nothing is recorded
// until the user presses Record.
import 'dart:io';

import 'package:record/record.dart';

/// What the controller records with; tests swap in a fake.
abstract class Mic {
  /// Asks for (or checks) microphone permission.
  Future<bool> hasPermission();

  /// Starts recording.
  Future<void> start();

  /// Stops; the WAV, or null when nothing was recorded.
  Future<List<int>?> stop();
}

/// The platform recorder, made on first use (so a test or a build without a microphone never
/// touches the plugin).
class PlatformMic implements Mic {
  AudioRecorder? _r;
  AudioRecorder get _rec => _r ??= AudioRecorder();

  @override
  Future<bool> hasPermission() => _rec.hasPermission();

  @override
  Future<void> start() async {
    final dir = await Directory.systemTemp.createTemp('bragi-rec');
    await _rec.start(
      const RecordConfig(
        encoder: AudioEncoder.wav,
        sampleRate: 16000,
        numChannels: 1,
      ),
      path: '${dir.path}/take.wav',
    );
  }

  @override
  Future<List<int>?> stop() async {
    final path = await _rec.stop();
    if (path == null) return null;
    final f = File(path);
    if (!f.existsSync()) return null;
    final bytes = await f.readAsBytes();
    try {
      await f.parent.delete(recursive: true);
    } catch (_) {}
    return bytes;
  }
}

/// `recording-01m07s.wav` for a take of [ms] milliseconds (as bragi-core names desktop takes).
String recordingName(int ms) {
  final s = ms ~/ 1000;
  String two(int n) => n.toString().padLeft(2, '0');
  return 'recording-${two(s ~/ 60)}m${two(s % 60)}s.wav';
}

/// How long a 16-bit PCM WAV plays, from its header (0 when it can't tell).
int wavMs(List<int> b) {
  if (b.length < 44) return 0;
  int u32(int at) =>
      b[at] | (b[at + 1] << 8) | (b[at + 2] << 16) | (b[at + 3] << 24);
  final byteRate = u32(28);
  if (byteRate == 0) return 0;
  return (b.length - 44) * 1000 ~/ byteRate;
}
