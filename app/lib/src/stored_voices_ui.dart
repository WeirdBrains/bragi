// Settings, Your voices: the clone-voice screen. Stored voices live on your inference nodes (Ymir's
// stored voices, /ymir/voices/1); this device keeps no copy. Add one (record or pick a WAV, what is
// said in it, a name, and the node's consent statement: your own voice only), then rename,
// disable and enable, delete (asked first) and preview it. The core does the work
// (bragi_core::stored_voices).
import 'dart:typed_data';

import 'package:file_picker/file_picker.dart';
import 'package:material_ui/material_ui.dart';

import 'api.dart';
import 'audio.dart';
import 'mic.dart';
import 'theme.dart';

/// The tile in Settings that opens [StoredVoicesScreen].
class StoredVoicesTile extends StatelessWidget {
  const StoredVoicesTile({super.key, required this.api, this.mic});

  final BragiApi api;
  final Mic? mic;

  @override
  Widget build(BuildContext context) => ListTile(
    key: const Key('open-stored-voices'),
    dense: true,
    leading: const Icon(Icons.record_voice_over_outlined),
    title: const Text('Your voices'),
    subtitle: const Text(
      'Clone your own voice for speech. Kept on your inference nodes, not on this device.',
    ),
    trailing: const Icon(Icons.chevron_right),
    onTap: () => Navigator.of(context).push(
      MaterialPageRoute<void>(
        builder: (_) => StoredVoicesScreen(api: api, mic: mic),
      ),
    ),
  );
}

String _seconds(BigInt ms) => '${(ms.toInt() / 1000).toStringAsFixed(1)} s';

class StoredVoicesScreen extends StatefulWidget {
  const StoredVoicesScreen({
    super.key,
    required this.api,
    this.mic,
    this.player,
    this.pick,
  });

  final BragiApi api;

  /// The microphone (the platform's when absent).
  final Mic? mic;

  /// Plays previews (the platform's player, or the scripted one in the demo build, when absent).
  final ClipBackend Function()? player;

  /// Picks a WAV file (the platform file picker when absent).
  final Future<List<int>?> Function()? pick;

  @override
  State<StoredVoicesScreen> createState() => _StoredVoicesScreenState();
}

class _StoredVoicesScreenState extends State<StoredVoicesScreen> {
  StoredVoicesView? _view;
  String? _error;
  String? _notice;
  bool _loading = true;
  ClipBackend? _player;

  @override
  void initState() {
    super.initState();
    _load();
  }

  @override
  void dispose() {
    _player?.stop();
    super.dispose();
  }

  Future<void> _load() async {
    setState(() => _loading = true);
    try {
      final v = await widget.api.storedVoices();
      if (!mounted) return;
      setState(() {
        _view = v;
        _error = null;
        _loading = false;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _error = '$e';
        _loading = false;
      });
    }
  }

  Future<void> _act(Future<String> Function() f) async {
    try {
      final n = await f();
      if (!mounted) return;
      setState(() {
        _notice = n;
        _error = null;
      });
      await _load();
    } catch (e) {
      if (!mounted) return;
      setState(() => _error = '$e');
    }
  }

  Future<void> _add() async {
    final v = _view;
    if (v == null) return;
    final added = await Navigator.of(context).push<StoredVoiceView>(
      MaterialPageRoute(
        builder: (_) => AddStoredVoiceScreen(
          api: widget.api,
          limits: v,
          mic: widget.mic ?? PlatformMic(),
          pick: widget.pick,
        ),
      ),
    );
    if (added != null) {
      setState(() => _notice = 'Stored ${added.name}.');
      await _load();
    }
  }

  Future<void> _rename(StoredVoiceView voice) async {
    final field = TextEditingController(text: voice.name);
    final name = await showDialog<String>(
      context: context,
      builder: (context) => AlertDialog(
        key: const Key('voice-rename'),
        title: Text('Rename ${voice.name}'),
        content: TextField(
          key: const Key('voice-rename-field'),
          controller: field,
          autofocus: true,
          decoration: const InputDecoration(labelText: 'Name'),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: const Text('Cancel'),
          ),
          FilledButton(
            key: const Key('voice-rename-ok'),
            onPressed: () => Navigator.pop(context, field.text.trim()),
            child: const Text('Rename'),
          ),
        ],
      ),
    );
    if (name == null || name.isEmpty || name == voice.name) return;
    await _act(() async {
      final v = await widget.api.storedVoiceRename(voice.id, name);
      return 'Renamed to ${v.name}.';
    });
  }

  Future<void> _enable(StoredVoiceView voice) async {
    final v = _view!;
    var mine = false;
    final ok = await showDialog<bool>(
      context: context,
      builder: (context) => StatefulBuilder(
        builder: (context, set) => AlertDialog(
          key: const Key('voice-enable'),
          title: Text('Use ${voice.name} again?'),
          content: CheckboxListTile(
            key: const Key('voice-enable-consent'),
            value: mine,
            onChanged: (x) => set(() => mine = x ?? false),
            title: const Text('This is my own voice'),
            subtitle: Text(v.consentText),
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context, false),
              child: const Text('Cancel'),
            ),
            FilledButton(
              key: const Key('voice-enable-ok'),
              onPressed: mine ? () => Navigator.pop(context, true) : null,
              child: const Text('Enable'),
            ),
          ],
        ),
      ),
    );
    if (ok != true) return;
    await _act(() async {
      final e = await widget.api.storedVoiceEnable(
        voice.id,
        true,
        v.consentVersion,
      );
      return '${e.name} is enabled.';
    });
  }

  Future<void> _delete(StoredVoiceView voice) async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        key: const Key('voice-delete-confirm'),
        title: Text('Delete ${voice.name}?'),
        content: const Text(
          'The voice and its clip are deleted on every node that holds it. This can\'t be undone.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            key: const Key('voice-delete-ok'),
            style: FilledButton.styleFrom(backgroundColor: BragiColors.error),
            onPressed: () => Navigator.pop(context, true),
            child: const Text('Delete'),
          ),
        ],
      ),
    );
    if (ok != true) return;
    await _act(() => widget.api.storedVoiceDelete(voice.id));
  }

  Future<void> _preview(StoredVoiceView voice) async {
    setState(() {
      _notice = 'Speaking a sample with ${voice.name}…';
      _error = null;
    });
    try {
      final s = await widget.api.storedVoicePreview(voice.id, null);
      final p = _player ??= (widget.player ?? ClipBackend.create)();
      final known = s.durationMs == null
          ? null
          : Duration(milliseconds: s.durationMs!.toInt());
      await p.load(s.name, s.audio, known);
      await p.play();
      if (!mounted) return;
      setState(
        () => _notice = 'Playing a sample of ${voice.name} (${s.model}).',
      );
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _notice = null;
        _error = '$e';
      });
    }
  }

  Widget _tile(StoredVoiceView voice) {
    final secondary = TextStyle(fontSize: 12, color: BragiColors.textSecondary);
    final details = [
      _seconds(voice.durationMs),
      voice.hasRefText ? 'transcript' : 'no transcript',
      if (voice.useCount > BigInt.zero) 'used ${voice.useCount} times',
      if (!voice.enabled) 'disabled',
    ].join(' · ');
    return ListTile(
      key: Key('voice-${voice.name}'),
      leading: Icon(
        voice.enabled ? Icons.record_voice_over : Icons.voice_over_off,
        color: voice.enabled ? BragiColors.warm : BragiColors.textSecondary,
      ),
      title: Text(voice.name),
      subtitle: Text(
        voice.description.isEmpty ? details : '${voice.description}\n$details',
        style: secondary,
      ),
      trailing: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          IconButton(
            key: Key('voice-preview-${voice.name}'),
            tooltip: 'Preview',
            icon: const Icon(Icons.play_circle_outline),
            onPressed: voice.enabled ? () => _preview(voice) : null,
          ),
          PopupMenuButton<String>(
            key: Key('voice-menu-${voice.name}'),
            onSelected: (a) => switch (a) {
              'rename' => _rename(voice),
              'disable' => _act(() async {
                final d = await widget.api.storedVoiceDisable(voice.id);
                return '${d.name} is disabled: nothing speaks with it until you enable it.';
              }),
              'enable' => _enable(voice),
              _ => _delete(voice),
            },
            itemBuilder: (_) => [
              const PopupMenuItem(
                key: Key('voice-rename-item'),
                value: 'rename',
                child: Text('Rename'),
              ),
              voice.enabled
                  ? const PopupMenuItem(
                      key: Key('voice-disable-item'),
                      value: 'disable',
                      child: Text('Disable'),
                    )
                  : const PopupMenuItem(
                      key: Key('voice-enable-item'),
                      value: 'enable',
                      child: Text('Enable'),
                    ),
              const PopupMenuItem(
                key: Key('voice-delete-item'),
                value: 'delete',
                child: Text('Delete'),
              ),
            ],
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final v = _view;
    final secondary = TextStyle(fontSize: 12, color: BragiColors.textSecondary);
    final full =
        v != null &&
        v.maxVoices > BigInt.zero &&
        BigInt.from(v.voices.length) >= v.maxVoices;
    return Scaffold(
      appBar: AppBar(
        title: const Text('Your voices'),
        actions: [
          IconButton(
            key: const Key('voices-refresh'),
            tooltip: 'Refresh',
            icon: const Icon(Icons.refresh),
            onPressed: _loading ? null : _load,
          ),
        ],
      ),
      floatingActionButton: v != null && v.ready && !full
          ? FloatingActionButton.extended(
              key: const Key('add-voice'),
              onPressed: _add,
              icon: const Icon(Icons.add),
              label: const Text('Add your voice'),
            )
          : null,
      body: ListView(
        children: [
          if (_loading && v == null)
            const Padding(
              padding: EdgeInsets.all(24),
              child: Center(child: CircularProgressIndicator()),
            ),
          if (v != null && !v.ready)
            Padding(
              key: const Key('voices-unavailable'),
              padding: const EdgeInsets.all(16),
              child: Text(
                v.reason ??
                    'None of your inference nodes keeps voices right now (${v.store}).',
              ),
            ),
          if (v != null && v.ready)
            Padding(
              key: const Key('voices-summary'),
              padding: const EdgeInsets.fromLTRB(16, 16, 16, 8),
              child: Text(
                '${v.voices.length} of ${v.maxVoices} voices, on ${v.node}. '
                'They stay on your inference nodes; this device keeps no copy.',
                style: secondary,
              ),
            ),
          if (v != null && v.ready && v.voices.isEmpty)
            const Padding(
              key: Key('voices-empty'),
              padding: EdgeInsets.all(16),
              child: Text(
                'No voices yet. Add your own: a few seconds of you speaking, and what you said.',
              ),
            ),
          if (v != null)
            for (final voice in v.voices) _tile(voice),
          if (_notice != null)
            Padding(
              padding: const EdgeInsets.all(16),
              child: Text(
                _notice!,
                key: const Key('voices-notice'),
                style: TextStyle(color: BragiColors.warm),
              ),
            ),
          if (_error != null)
            Padding(
              padding: const EdgeInsets.all(16),
              child: Text(
                _error!,
                key: const Key('voices-error'),
                style: TextStyle(color: BragiColors.error),
              ),
            ),
          const SizedBox(height: 96),
        ],
      ),
    );
  }
}

/// Adding a voice: the clip (recorded or picked), what is said in it, a name, and consent.
class AddStoredVoiceScreen extends StatefulWidget {
  const AddStoredVoiceScreen({
    super.key,
    required this.api,
    required this.limits,
    required this.mic,
    this.pick,
  });

  final BragiApi api;

  /// The node's limits and consent statement.
  final StoredVoicesView limits;
  final Mic mic;
  final Future<List<int>?> Function()? pick;

  @override
  State<AddStoredVoiceScreen> createState() => _AddStoredVoiceScreenState();
}

class _AddStoredVoiceScreenState extends State<AddStoredVoiceScreen> {
  final _name = TextEditingController();
  final _text = TextEditingController();
  Uint8List? _clip;
  VoiceClipView? _check;
  bool _recording = false;
  bool _mine = false;
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _name.addListener(() => setState(() {}));
  }

  @override
  void dispose() {
    if (_recording) widget.mic.stop();
    _name.dispose();
    _text.dispose();
    super.dispose();
  }

  void _take(List<int> bytes) {
    final b = Uint8List.fromList(bytes);
    setState(() {
      _clip = b;
      _check = widget.api.storedVoiceCheckClip(
        b,
        widget.limits.maxReferenceSeconds,
        widget.limits.maxReferenceBytes,
      );
      _error = null;
    });
  }

  Future<void> _record() async {
    try {
      if (_recording) {
        final wav = await widget.mic.stop();
        setState(() => _recording = false);
        if (wav != null) _take(wav);
        return;
      }
      if (!await widget.mic.hasPermission()) {
        setState(
          () => _error = 'Bragi needs the microphone to record your voice.',
        );
        return;
      }
      await widget.mic.start();
      setState(() {
        _recording = true;
        _error = null;
      });
    } catch (e) {
      setState(() {
        _recording = false;
        _error = '$e';
      });
    }
  }

  Future<void> _pick() async {
    try {
      final List<int>? bytes;
      if (widget.pick != null) {
        bytes = await widget.pick!();
      } else {
        final r = await FilePicker.platform.pickFiles(
          dialogTitle: 'A WAV of your voice',
          type: FileType.custom,
          allowedExtensions: const ['wav'],
          withData: true,
        );
        bytes = r?.files.single.bytes;
      }
      if (bytes != null) _take(bytes);
    } catch (e) {
      setState(() => _error = '$e');
    }
  }

  bool get _ready =>
      _clip != null &&
      _check?.ok == true &&
      _name.text.trim().isNotEmpty &&
      _mine &&
      !_recording &&
      !_saving;

  Future<void> _save() async {
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      final v = await widget.api.storedVoiceAdd(
        NewStoredVoiceForm(
          name: _name.text.trim(),
          refText: _text.text.trim().isEmpty ? null : _text.text.trim(),
          audio: _clip!,
          ownVoice: _mine,
          statementVersion: widget.limits.consentVersion,
        ),
      );
      if (!mounted) return;
      Navigator.of(context).pop(v);
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = '$e';
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final l = widget.limits;
    final secondary = TextStyle(fontSize: 12, color: BragiColors.textSecondary);
    final c = _check;
    return Scaffold(
      appBar: AppBar(title: const Text('Add your voice')),
      body: ListView(
        padding: const EdgeInsets.all(16),
        children: [
          Text(
            'Record ${l.maxReferenceSeconds > 0 ? 'up to ${l.maxReferenceSeconds} s' : 'a few seconds'} of '
            'you speaking clearly, or pick a WAV. It is sent to ${l.node} and kept there, encrypted; not on this device.',
            style: secondary,
          ),
          const SizedBox(height: 12),
          Wrap(
            spacing: 12,
            children: [
              FilledButton.icon(
                key: const Key('voice-record'),
                onPressed: _saving ? null : _record,
                icon: Icon(_recording ? Icons.stop : Icons.mic),
                label: Text(
                  _recording
                      ? 'Stop'
                      : (_clip == null ? 'Record' : 'Record again'),
                ),
              ),
              OutlinedButton.icon(
                key: const Key('voice-pick'),
                onPressed: _recording || _saving ? null : _pick,
                icon: const Icon(Icons.audio_file_outlined),
                label: const Text('Pick a WAV'),
              ),
            ],
          ),
          if (c != null)
            Padding(
              padding: const EdgeInsets.only(top: 8),
              child: Text(
                c.ok
                    ? 'Clip: ${_seconds(c.durationMs)}, ${c.sampleRate} Hz, ${c.channels == 1 ? 'mono' : '${c.channels} channels'}.'
                    : c.error ?? 'This clip can\'t be used.',
                key: const Key('voice-clip'),
                style: TextStyle(
                  color: c.ok ? BragiColors.warm : BragiColors.error,
                ),
              ),
            ),
          const SizedBox(height: 16),
          TextField(
            key: const Key('voice-ref-text'),
            controller: _text,
            maxLines: 3,
            maxLength: l.maxRefTextChars > BigInt.zero
                ? l.maxRefTextChars.toInt()
                : null,
            decoration: const InputDecoration(
              labelText: 'What you say in the clip',
              helperText: 'Word for word. Some speech models need it to clone a voice; all do better with it.',
            ),
          ),
          const SizedBox(height: 8),
          TextField(
            key: const Key('voice-name'),
            controller: _name,
            maxLength: 64,
            decoration: const InputDecoration(
              labelText: 'Name',
              hintText: 'My voice',
            ),
          ),
          const SizedBox(height: 8),
          CheckboxListTile(
            key: const Key('voice-consent'),
            contentPadding: EdgeInsets.zero,
            value: _mine,
            onChanged: (x) => setState(() => _mine = x ?? false),
            title: const Text('This is my own voice'),
            subtitle: Text(l.consentText, style: secondary),
          ),
          Text(
            'Only your own voice can be stored. Your linked devices can speak with it; guests can\'t.',
            style: secondary,
          ),
          const SizedBox(height: 16),
          FilledButton(
            key: const Key('voice-save'),
            onPressed: _ready ? _save : null,
            child: Text(_saving ? 'Storing…' : 'Store voice'),
          ),
          if (_error != null)
            Padding(
              padding: const EdgeInsets.only(top: 12),
              child: Text(
                _error!,
                key: const Key('voice-add-error'),
                style: TextStyle(color: BragiColors.error),
              ),
            ),
        ],
      ),
    );
  }
}
