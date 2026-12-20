"""Phase 3 packaged smoke helper; invoke while a desktop draft is open.

The caller opens an editor with distinctive draft text before calling this helper,
then provides the existing service ID and the fixture marker path. Selectors and
schema must be checked against the integrated Phase 3 build before use.
"""
import json
import subprocess
import uuid


def exercise(binary, connection, service_id, marker, ui, application, text, wait_for):
    def cli(*args, input_value=None, expected=0):
        result = subprocess.run([str(binary), '--connection', str(connection), *args, '--json'],
                                input=json.dumps(input_value) if input_value is not None else None,
                                text=True, capture_output=True, timeout=45)
        assert result.returncode == expected, (args, result.returncode, result.stdout, result.stderr)
        reply = json.loads(result.stdout)
        assert reply['ok'] == (expected == 0), reply
        return reply

    change = {'kind': 'recipe', 'name': 'CLI smoke recipe',
              'targets': [{'kind': 'command', 'id': service_id}]}
    cli('definitions', 'validate', '--stdin', input_value=change)
    denied = cli('definitions', 'preview', '--stdin', input_value=change, expected=3)
    assert denied['error']['code'] == 'DEFINITION_EDITS_DISABLED', denied
    assert not marker.exists(), 'Validation or denied preview ran a command'
    # This switch must be turned on in Settings before opening the stale editor.
    # The caller switches it on now and restores the same unsaved draft.
    return cli, change


def apply_and_check(cli, change, marker, ui, application, text, wait_for, draft_text, *, button_role):
    first = cli('definitions', 'preview', '--stdin', input_value=change)
    second = cli('definitions', 'preview', '--stdin', input_value=change)
    data = first['data']
    request_id = str(uuid.uuid4())
    args = ('definitions', 'apply', '--preview', data['previewId'], '--session', first['sessionId'],
            '--config-revision', str(data['configRevision']), '--request-id', request_id)
    applied = cli(*args)
    replay = cli(*args)
    assert replay == applied, (applied, replay)
    recipe_id = applied['data']['targets'][0]['id']
    inspected = cli('definitions', 'inspect', '--recipe', recipe_id)
    assert inspected['data'], inspected
    other = second['data']
    cli('definitions', 'apply', '--preview', other['previewId'], '--session', second['sessionId'],
        '--config-revision', str(other['configRevision']), '--request-id', str(uuid.uuid4()), expected=4)
    wait_for('stale desktop draft', lambda: ui.find(button_role, 'Use revision ', exact=False))
    assert draft_text in text(application), 'Desktop draft was discarded'
    assert not marker.exists(), 'Definition preview or apply executed a fixture command'
    return applied
