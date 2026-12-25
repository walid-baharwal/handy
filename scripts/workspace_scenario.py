"""Exercise a large disposable stack through the native UI and owner CLI."""

import json
import subprocess
import uuid


def exercise(binary, connection, workspace, ui, wait_for, button_role, atspi):
    def control(action, body, confirm=False):
        command = [str(binary), "--connection", str(connection), "control", action, "--stdin", "--json"]
        if confirm:
            command.append("--confirm")
        result = subprocess.run(command, input=json.dumps(body), text=True, capture_output=True,
                                timeout=45, check=True)
        response = json.loads(result.stdout)
        assert response["ok"], action
        return response["data"]

    def snapshot():
        return control("get_snapshot", {"labId": "default"})

    stack_id = str(uuid.uuid4())
    ids = [str(uuid.uuid4()) for _ in range(32)]
    stack = {"id": stack_id, "name": "Workspace smoke", "baseDir": str(workspace), "commandIds": ids}
    commands = [{"id": service, "projectId": stack_id, "name": f"Payments API {index:02}",
                 "cwd": ".", "command": "[structured process]",
                 "execution": {"start": {"executable": "/usr/bin/true", "args": []}}}
                for index, service in enumerate(ids)]
    preview = control("preview_desktop_project", {
        "project": stack, "commands": commands, "expectedConfigRevision": snapshot()["configRevision"]})
    control("apply_definition", {"request": {
        "previewId": preview["previewId"], "expectedSessionId": preview["sessionId"],
        "expectedConfigRevision": preview["configRevision"], "requestId": str(uuid.uuid4())}}, True)
    assert snapshot()["config"]["projects"][stack_id]["commandIds"] == ids
    ui.click("01 Stacks", pointer=True)
    selected = commands[-1]["name"]
    ui.fill("Search stacks and services", selected)
    wait_for("single matching service", lambda: ui.find(None, "More for " + selected)
             and not ui.find(None, "More for " + commands[0]["name"]))
    assert ui.find(button_role, "Run all 32"), "Filter narrowed the displayed bulk action"
    ui.click("More for " + selected, role=None, pointer=True)
    wait_for("selected service details", lambda: ui.find(button_role, "Close dialog") and ui.find(button_role, "Versions"))
    subprocess.run([str(ui.xdotool), "key", "--clearmodifiers", "Escape"], check=True)
    wait_for("keyboard focus back in stack", lambda:
             ui.find(None, "More for " + selected).get_state_set().contains(atspi.StateType.FOCUSED))
    ui.click("Logs", pointer=True)
    wait_for("service console", lambda: ui.find(None, "Search session logs"))
    ui.click("01 Stacks", pointer=True)
    wait_for("filter restored", lambda: ui.find(button_role, "Run all 32"))
    current = snapshot()
    assert not current["activations"], "Inspection started a service"
    control("delete_project", {"id": stack_id, "expectedRevision": current["configRevision"]}, True)
    assert stack_id not in snapshot()["config"]["projects"]
    ui.click("Automation settings", role=atspi.Role.UNKNOWN)
