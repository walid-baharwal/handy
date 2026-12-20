"""Owner control CLI lifecycle fixture; caller provides fresh isolated desktop/profile."""
import json, subprocess, time, uuid
from pathlib import Path


def exercise(binary, connection, workspace):
    workspace = Path(workspace)
    marker = workspace / 'agent-started'
    service_id, project_id, recipe_id = [str(uuid.uuid4()) for _ in range(3)]
    def control(action, body, confirm=False, expected=0):
        command = [str(binary), '--connection', str(connection), 'control', action, '--stdin', '--json']
        if confirm: command.append('--confirm')
        result = subprocess.run(command, input=json.dumps(body), text=True, capture_output=True, timeout=45)
        assert result.returncode == expected, (action, result.returncode, result.stdout, result.stderr)
        response = json.loads(result.stdout)
        assert response['ok'] == (expected == 0), response
        return response['data'] if expected == 0 else response
    def apply(preview):
        request = {'request': {'previewId':preview['previewId'],
          'expectedSessionId':preview['sessionId'], 'expectedConfigRevision':preview['configRevision'],
          'requestId':str(uuid.uuid4())}}
        denied = control('apply_definition', request, expected=2)
        assert denied['error']['code'] == 'CONTROL_CONFIRMATION_REQUIRED', denied
        return control('apply_definition', request, confirm=True)
    initial = control('get_snapshot', {'labId':'default'})
    session = initial['sessionId']; revision = initial['configRevision']
    project = {'id':project_id,'name':'Agent fixture stack','baseDir':str(workspace),'commandIds':[service_id]}
    service = {'id':service_id,'projectId':project_id,'name':'Agent fixture service','cwd':'.',
       'command':'[structured process]','execution':{'start':{'executable':'/usr/bin/python3',
         'args':['-c',"import pathlib,time; pathlib.Path('agent-started').write_text('started'); time.sleep(60)"]}}}
    preview = control('preview_desktop_project',{'project':project,'commands':[service],'expectedConfigRevision':revision})
    apply(preview)
    assert not marker.exists(), 'Project preview or apply executed the fixture'
    trust = control('review_definition_trust',{'serviceId':service_id})
    assert not trust['approved'], trust
    control('approve_definition_trust',{'serviceId':service_id,'expectedConfigRevision':trust['configRevision'],
                                         'executionRevision':trust['executionRevision'], 'expectedExecution':service['execution']},confirm=True)
    assert not marker.exists(), 'Trust approval executed the fixture'
    current = control('get_snapshot',{'labId':'default'})
    recipe = {'id':recipe_id,'name':'Agent fixture recipe','targets':[{'kind':'command','id':service_id}]}
    preview = control('preview_desktop_recipe',{'recipe':recipe,'expectedConfigRevision':current['configRevision']})
    apply(preview)
    assert not marker.exists(), 'Recipe editing executed the fixture'
    operation = control('start_target',{'labId':'default','target':{'kind':'group','id':recipe_id},
                      'requestId':str(uuid.uuid4()),'expectedSessionId':session})
    def wait_operation(operation_id):
        deadline=time.monotonic()+30
        while time.monotonic()<deadline:
            state=control('get_operation',{'id':operation_id})
            if state['state'] not in ('queued','running'):
                assert state['state']=='succeeded', state
                return state
            time.sleep(.1)
        raise AssertionError('Operation did not finish')
    wait_operation(operation['id'])
    deadline=time.monotonic()+10
    while not marker.exists() and time.monotonic()<deadline: time.sleep(.1)
    assert marker.read_text() == 'started'
    stop=control('stop_activation',{'labId':'default','activationId':operation['activationId'],
                 'requestId':str(uuid.uuid4()),'expectedSessionId':session},confirm=True)
    wait_operation(stop['id'])
    current=control('get_snapshot',{'labId':'default'})
    assert not any(a['id'] == operation['activationId'] and a['state'] == 'active' for a in current['activations']), current['activations']
    recipe['name']='Agent fixture recipe updated'
    preview=control('preview_desktop_recipe',{'recipe':recipe,'expectedConfigRevision':current['configRevision']})
    apply(preview)
    current=control('get_snapshot',{'labId':'default'})
    assert current['config']['groups'][recipe_id]['name'] == recipe['name']
    control('delete_group',{'id':recipe_id,'expectedRevision':current['configRevision']},confirm=True)
    current=control('get_snapshot',{'labId':'default'})
    control('delete_project',{'id':project_id,'expectedRevision':current['configRevision']},confirm=True)
    current=control('get_snapshot',{'labId':'default'})
    assert project_id not in current['config']['projects'] and recipe_id not in current['config']['groups']
    return {'projectCreated':True,'recipeCreated':True,'noImplicitExecution':True,'startedAndReleased':True,'updatedAndRemoved':True}
