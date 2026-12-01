// Voice in the app, through the real bridge and bragi-core against the in-process demo node
// (its fake transcriber and speaker answer at once): a sound waiting in the message box goes to
// text in its place, the answer is read aloud on the chat's clip player (the scripted one) and
// pauses, and an audio card in the chat goes to text too.
//
//   cargo build -p bragi-bridge
//   BRAGI_BRIDGE_LIB=$CARGO_TARGET_DIR/debug/libbragi_bridge.so flutter test --dart-define=BRAGI_DEMO=true test/voice_test.dart
import 'dart:io';

import 'package:bragi/src/api.dart';
import 'package:bragi/src/app.dart';
import 'package:bragi/src/controller.dart';
import 'package:bragi/src/mic.dart';
import 'package:bragi/src/rust/api/bragi.dart' as rust;
import 'package:bragi/src/rust/frb_generated.dart';
import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/widgets.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart';
import 'package:flutter_test/flutter_test.dart';

/// A silent mono 16 kHz WAV of [ms] milliseconds.
Uint8List silentWav(int ms) {
  const rate = 16000;
  final data = rate * ms ~/ 1000 * 2;
  final b = ByteData(44 + data);
  void tag(int at, String s) {
    for (var i = 0; i < 4; i++) {
      b.setUint8(at + i, s.codeUnitAt(i));
    }
  }

  tag(0, 'RIFF');
  b.setUint32(4, 36 + data, Endian.little);
  tag(8, 'WAVE');
  tag(12, 'fmt ');
  b.setUint32(16, 16, Endian.little);
  b.setUint16(20, 1, Endian.little);
  b.setUint16(22, 1, Endian.little);
  b.setUint32(24, rate, Endian.little);
  b.setUint32(28, rate * 2, Endian.little);
  b.setUint16(32, 2, Endian.little);
  b.setUint16(34, 16, Endian.little);
  tag(36, 'data');
  b.setUint32(40, data, Endian.little);
  return b.buffer.asUint8List();
}

/// A microphone that "records" [ms] of silence, and can be refused.
class FakeMic implements Mic {
  FakeMic(this.ms, {this.allowed = true});
  final int ms;
  bool allowed;
  bool on = false;

  @override
  Future<bool> hasPermission() async => allowed;

  @override
  Future<void> start() async => on = true;

  @override
  Future<List<int>?> stop() async {
    on = false;
    return silentWav(ms);
  }
}

void main() {
  late Directory dir;

  setUpAll(() async {
    final lib = Platform.environment['BRAGI_BRIDGE_LIB'];
    await RustLib.init(
      externalLibrary: lib == null ? null : ExternalLibrary.open(lib),
    );
    dir = Directory.systemTemp.createTempSync('bragi-voice-test');
  });

  tearDownAll(() async {
    await rust.shutdown();
    dir.deleteSync(recursive: true);
  });

  testWidgets('to text into the message box, then the answer read aloud', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(412, 1400);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    await tester.runAsync(
      () => rust.startDemo(
        dir: dir.path,
        label: 'Bragi voice test',
        acceptAfterMs: 200,
        wordDelayMs: 10,
      ),
    );
    final c = BragiController(const RustBragiApi());
    await tester.runAsync(c.attach);
    await tester.pumpWidget(BragiApp(controller: c));

    Future<void> until(String what, bool Function() done) async {
      for (var i = 0; i < 600; i++) {
        if (done()) return;
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 50)),
        );
        await tester.pump(const Duration(milliseconds: 50));
      }
      fail('timed out waiting for $what (notice: ${c.notice})');
    }

    bool shown(String key) => find.byKey(Key(key)).evaluate().isNotEmpty;
    String prompt() => tester
        .widget<EditableText>(
          find.descendant(
            of: find.byKey(const Key('prompt')),
            matching: find.byType(EditableText),
          ),
        )
        .controller
        .text;

    await until('the pairing screen', () => shown('show-code'));
    await tester.tap(find.byKey(const Key('show-code')));
    await until('the check code', () => shown('codes-match'));
    await tester.tap(find.byKey(const Key('codes-match')));
    await until('the models', () => c.linked && c.models.isNotEmpty);
    for (var i = 0; i < 100 && !c.canSpeak; i++) {
      await tester.runAsync(c.refreshVoice);
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 100)),
      );
    }
    expect(c.canSpeak, isTrue, reason: 'the demo pool lists its speaker');
    await tester.pump();
    expect(c.voice!.speaker, 'kokoro-82m');
    expect(c.voice!.voices, contains('af_heart'));

    // A sound in the message box: To text puts the transcript there, in its place.
    c.attachFile('memo.wav', silentWav(2000));
    await tester.pump();
    expect(shown('to-text-0'), isTrue);
    await tester.tap(find.byKey(const Key('to-text-0')));
    await until(
      'the transcript',
      () => c.transcribing == null && c.attachments.isEmpty,
    );
    await tester.pump();
    expect(prompt(), 'This is the demo transcript of a 2.0 second clip.');
    expect(c.notice, contains('whisper-large-v3-turbo'));

    await tester.tap(find.byKey(const Key('send')));
    await until(
      'the answer',
      () =>
          !c.streaming &&
          c.messages.length == 2 &&
          c.messages.last.state == 'complete',
    );
    final answer = c.messages.last;
    await until('Read aloud', () => shown('read-aloud-${answer.id}'));
    await tester.tap(find.byKey(Key('read-aloud-${answer.id}')));
    await until(
      'the reading',
      () =>
          c.clip?.file == BragiController.speechKey(answer.id) &&
          c.clip!.playing,
    );
    await tester.tap(find.byKey(Key('read-aloud-${answer.id}')));
    await until('the pause', () => c.clip?.playing == false);
    await tester.runAsync(c.stopClip);

    // An audio card in the chat goes to text too.
    c.attachFile('note.wav', silentWav(1000));
    await tester.enterText(find.byKey(const Key('prompt')), 'Listen');
    await tester.tap(find.byKey(const Key('send')));
    await until(
      'the second answer',
      () =>
          !c.streaming &&
          c.messages.length == 4 &&
          c.messages.last.state == 'complete',
    );
    final card = c.messages[2].files.single;
    await until('the card', () => shown('to-text-${card.id}'));
    await tester.tap(find.byKey(Key('to-text-${card.id}')));
    await until(
      'the card transcript',
      () => c.transcribing == null && prompt().isNotEmpty,
    );
    expect(prompt(), 'This is the demo transcript of a 1.0 second clip.');

    // Record from the microphone (a fake): refused says so; allowed, Stop puts the take in the
    // message box as a sound, and To text transcribes it.
    await tester.enterText(find.byKey(const Key('prompt')), '');
    final mic = FakeMic(3000, allowed: false);
    c.mic = mic;
    await tester.pump();
    await tester.tap(find.byKey(const Key('record')));
    await until('the refusal', () => c.notice?.contains('microphone') ?? false);
    expect(c.recording, isFalse);
    mic.allowed = true;
    await tester.tap(find.byKey(const Key('record')));
    await until('recording', () => c.recording);
    expect(mic.on, isTrue);
    await tester.pump();
    expect(find.byIcon(Icons.stop_circle), findsOneWidget);
    await tester.tap(find.byKey(const Key('record')));
    await until('the take', () => !c.recording && c.attachments.length == 1);
    expect(c.attachments.single.name, 'recording-00m03s.wav');
    await tester.pump();
    await tester.tap(find.byKey(const Key('to-text-0')));
    await until(
      'the take transcript',
      () => c.transcribing == null && c.attachments.isEmpty,
    );
    await tester.pump();
    expect(prompt(), 'This is the demo transcript of a 3.0 second clip.');
  });
}
