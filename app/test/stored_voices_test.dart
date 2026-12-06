// SV5: Settings, Your voices (the clone-voice screen): add (a picked WAV, the transcript, a name,
// consent to your own voice), list, preview, rename, disable and enable (consent again), and
// delete (asked first). A fake API; no bridge needed.
import 'dart:typed_data';

import 'package:bragi/src/api.dart';
import 'package:bragi/src/audio.dart';
import 'package:bragi/src/mic.dart';
import 'package:bragi/src/stored_voices_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

const _statement = 'I confirm this is my own voice.';

StoredVoiceView _voice(String id, String name, {bool enabled = true}) =>
    StoredVoiceView(
      id: id,
      name: name,
      description: '',
      enabled: enabled,
      durationMs: BigInt.from(4200),
      bytes: BigInt.from(64000),
      hasRefText: true,
      useCount: BigInt.zero,
      lastUsedAt: null,
      line: name,
    );

class _VoicesApi implements BragiApi {
  _VoicesApi({this.ready = true});

  final bool ready;
  final voices = <StoredVoiceView>[];
  final calls = <String>[];
  NewStoredVoiceForm? added;

  @override
  Future<StoredVoicesView> storedVoices() async => StoredVoicesView(
    node: 'inf1',
    store: ready ? 'ready' : 'none',
    reason: ready ? null : 'No inference node keeps voices yet.',
    ready: ready,
    voices: List.of(voices),
    maxVoices: BigInt.from(5),
    maxReferenceSeconds: 30,
    maxReferenceBytes: BigInt.from(1 << 20),
    maxRefTextChars: BigInt.from(500),
    consentText: _statement,
    consentVersion: 2,
  );

  @override
  VoiceClipView storedVoiceCheckClip(
    List<int> audio,
    int maxSeconds,
    BigInt maxBytes,
  ) => audio.length > 10
      ? VoiceClipView(
          ok: true,
          durationMs: BigInt.from(4200),
          sampleRate: 16000,
          channels: 1,
          error: null,
        )
      : VoiceClipView(
          ok: false,
          durationMs: BigInt.zero,
          sampleRate: 0,
          channels: 0,
          error: 'the clip must be a WAV (16-bit PCM)',
        );

  @override
  Future<StoredVoiceView> storedVoiceAdd(NewStoredVoiceForm form) async {
    added = form;
    final v = _voice('v${voices.length + 1}', form.name);
    voices.add(v);
    return v;
  }

  StoredVoiceView _swap(
    String id,
    StoredVoiceView Function(StoredVoiceView) f,
  ) {
    final i = voices.indexWhere((v) => v.id == id);
    voices[i] = f(voices[i]);
    return voices[i];
  }

  @override
  Future<StoredVoiceView> storedVoiceRename(String voice, String name) async {
    calls.add('rename $voice $name');
    return _swap(voice, (v) => _voice(v.id, name, enabled: v.enabled));
  }

  @override
  Future<StoredVoiceView> storedVoiceDisable(String voice) async {
    calls.add('disable $voice');
    return _swap(voice, (v) => _voice(v.id, v.name, enabled: false));
  }

  @override
  Future<StoredVoiceView> storedVoiceEnable(
    String voice,
    bool ownVoice,
    int statementVersion,
  ) async {
    calls.add('enable $voice $ownVoice $statementVersion');
    return _swap(voice, (v) => _voice(v.id, v.name));
  }

  @override
  Future<String> storedVoiceDelete(String voice) async {
    calls.add('delete $voice');
    voices.removeWhere((v) => v.id == voice);
    return 'deleted';
  }

  @override
  Future<SpeechOut> storedVoicePreview(String voice, String? text) async {
    calls.add('preview $voice');
    return SpeechOut(
      audio: Uint8List(100),
      format: 'wav',
      mime: 'audio/wav',
      name: 'preview.wav',
      durationMs: BigInt.from(1500),
      model: 'voxcpm2',
      ignored: const [],
    );
  }

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      throw UnimplementedError('${invocation.memberName}');
}

class _NoMic implements Mic {
  @override
  Future<bool> hasPermission() async => false;
  @override
  Future<void> start() async {}
  @override
  Future<List<int>?> stop() async => null;
}

Widget _wrap(BragiApi api, {Future<List<int>?> Function()? pick}) =>
    MaterialApp(
      home: StoredVoicesScreen(
        api: api,
        mic: _NoMic(),
        player: ScriptedClipBackend.new,
        pick: pick,
      ),
    );

Future<void> _menu(WidgetTester t, String name, String item) async {
  await t.tap(find.byKey(Key('voice-menu-$name')));
  await t.pumpAndSettle();
  await t.tap(find.byKey(Key(item)));
  await t.pumpAndSettle();
}

void main() {
  testWidgets('no node keeps voices: it says why and offers no Add', (t) async {
    await t.pumpWidget(_wrap(_VoicesApi(ready: false)));
    await t.pumpAndSettle();
    expect(find.byKey(const Key('voices-unavailable')), findsOneWidget);
    expect(find.text('No inference node keeps voices yet.'), findsOneWidget);
    expect(find.byKey(const Key('add-voice')), findsNothing);
  });

  testWidgets('adding needs a usable clip, a name and consent', (t) async {
    final api = _VoicesApi();
    await t.pumpWidget(_wrap(api, pick: () async => List<int>.filled(64, 1)));
    await t.pumpAndSettle();
    expect(find.byKey(const Key('voices-empty')), findsOneWidget);
    await t.tap(find.byKey(const Key('add-voice')));
    await t.pumpAndSettle();
    bool saveOn() =>
        t.widget<FilledButton>(find.byKey(const Key('voice-save'))).onPressed !=
        null;
    expect(saveOn(), isFalse);
    expect(
      find.text(_statement),
      findsOneWidget,
      reason: 'the node\'s statement is shown',
    );

    await t.tap(find.byKey(const Key('voice-pick')));
    await t.pumpAndSettle();
    expect(find.textContaining('Clip: 4.2 s, 16000 Hz, mono'), findsOneWidget);
    await t.enterText(find.byKey(const Key('voice-ref-text')), 'zebra quartz');
    await t.enterText(find.byKey(const Key('voice-name')), 'My voice');
    await t.pump();
    expect(saveOn(), isFalse, reason: 'no consent yet');
    await t.tap(find.byKey(const Key('voice-consent')));
    await t.pump();
    expect(saveOn(), isTrue);
    await t.tap(find.byKey(const Key('voice-save')));
    await t.pumpAndSettle();

    final f = api.added!;
    expect(
      (f.name, f.refText, f.ownVoice, f.statementVersion),
      ('My voice', 'zebra quartz', true, 2),
    );
    expect(f.audio.length, 64);
    expect(find.byKey(const Key('voice-My voice')), findsOneWidget);
    expect(find.text('Stored My voice.'), findsOneWidget);
  });

  testWidgets('a clip that is not a WAV is refused before anything is sent', (
    t,
  ) async {
    final api = _VoicesApi();
    await t.pumpWidget(_wrap(api, pick: () async => [1, 2, 3]));
    await t.pumpAndSettle();
    await t.tap(find.byKey(const Key('add-voice')));
    await t.pumpAndSettle();
    await t.tap(find.byKey(const Key('voice-pick')));
    await t.pumpAndSettle();
    expect(find.text('the clip must be a WAV (16-bit PCM)'), findsOneWidget);
    await t.enterText(find.byKey(const Key('voice-name')), 'Mine');
    await t.tap(find.byKey(const Key('voice-consent')));
    await t.pump();
    expect(
      t.widget<FilledButton>(find.byKey(const Key('voice-save'))).onPressed,
      isNull,
    );
  });

  testWidgets(
    'preview, rename, disable, enable with consent, delete when confirmed',
    (t) async {
      final api = _VoicesApi()..voices.add(_voice('v1', 'Narrator'));
      await t.pumpWidget(_wrap(api));
      await t.pumpAndSettle();

      await t.tap(find.byKey(const Key('voice-preview-Narrator')));
      await t.pump();
      await t.pump();
      expect(api.calls, ['preview v1']);
      expect(
        find.text('Playing a sample of Narrator (voxcpm2).'),
        findsOneWidget,
      );
      await t.pump(const Duration(seconds: 2));

      await _menu(t, 'Narrator', 'voice-rename-item');
      await t.enterText(
        find.byKey(const Key('voice-rename-field')),
        'Storyteller',
      );
      await t.tap(find.byKey(const Key('voice-rename-ok')));
      await t.pumpAndSettle();
      expect(api.calls.last, 'rename v1 Storyteller');
      expect(find.byKey(const Key('voice-Storyteller')), findsOneWidget);

      await _menu(t, 'Storyteller', 'voice-disable-item');
      expect(api.calls.last, 'disable v1');
      expect(
        t
            .widget<IconButton>(
              find.byKey(const Key('voice-preview-Storyteller')),
            )
            .onPressed,
        isNull,
        reason: 'a disabled voice does not preview',
      );

      await _menu(t, 'Storyteller', 'voice-enable-item');
      expect(find.byKey(const Key('voice-enable')), findsOneWidget);
      expect(
        t
            .widget<FilledButton>(find.byKey(const Key('voice-enable-ok')))
            .onPressed,
        isNull,
        reason: 'consent first',
      );
      await t.tap(find.byKey(const Key('voice-enable-consent')));
      await t.pump();
      await t.tap(find.byKey(const Key('voice-enable-ok')));
      await t.pumpAndSettle();
      expect(api.calls.last, 'enable v1 true 2');

      await _menu(t, 'Storyteller', 'voice-delete-item');
      expect(find.byKey(const Key('voice-delete-confirm')), findsOneWidget);
      await t.tap(find.text('Cancel'));
      await t.pumpAndSettle();
      expect(
        api.calls.last,
        'enable v1 true 2',
        reason: 'Cancel deletes nothing',
      );
      await _menu(t, 'Storyteller', 'voice-delete-item');
      await t.tap(find.byKey(const Key('voice-delete-ok')));
      await t.pumpAndSettle();
      expect(api.calls.last, 'delete v1');
      expect(find.byKey(const Key('voices-empty')), findsOneWidget);
    },
  );
}
