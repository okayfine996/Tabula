#!/usr/bin/env python3
"""Tests the external agents with their real adapters and a fake model service.

make test-agents                               installs the supported adapters with npm, tests them,
                                               and lets Tabula install them itself
python3 scripts/agent-tests.py codex           only tests one of them
python3 scripts/agent-tests.py --binary PATH   uses this test binary instead of building one

No account is needed and nothing goes to an AI service. The home folder of the test has what a user
can have configured: hooks, a permission for every command, a command that runs after an answer,
another MCP server, a collector for telemetry and skills. The folder above the session is a project
with settings of its own. Nothing of it may run or reach the model, and the model may only be
offered the tools of Tabula. The conversation names a file and a skill, as a row could. Run this
before another version of an adapter is accepted in src/ai/external.
"""
import argparse
import http.server
import importlib.util
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
# This stands in files that a row or a question can name. The model must not get it.
SECRET = "CONTENT-OF-A-LOCAL-FILE"
# The two ways in which Codex offers tools to a model.
CODEX_MODELS = ("gpt-5.5", "gpt-6.3-astra")
# What an agent offers beside the tools of Tabula. None of it reaches the computer: a placeholder
# of Claude, and in Codex the resources of MCP servers, of which only ours is on, a question that
# gets no answer, and a script that can only call the other tools.
HARMLESS = {
    "claude": {"DeferredToolPlaceholder"},
    "codex": {"functions/exec", "functions/wait", "message_user/request_user_input",
              "message_user__request_user_input", "list_mcp_resources",
              "list_mcp_resource_templates", "read_mcp_resource"},
}


def supported(agent):
    source = (ROOT / f"src/ai/external/{agent}.rs").read_text()
    package, version = re.search(r'PACKAGE: .* = \("([^"]+)", "([^"]+)"\)', source).groups()
    program = re.search(r'PROGRAM: &str = "([^"]+)"', source).group(1)
    return package, version, program


def build():
    spec = importlib.util.spec_from_file_location("docker_tests", ROOT / "scripts/docker-tests.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.test_binary()


def install(agent, folder):
    package, version, name = supported(agent)
    root = Path(os.environ.get("TABULA_AGENT_CACHE", folder)).resolve()
    cached = root / f"{agent}-{version}"
    program = cached / "node_modules/.bin" / name
    if not program.exists():
        cached.mkdir(parents=True, exist_ok=True)
        print(f"Installing {package}@{version}", flush=True)
        subprocess.run(["npm", "install", "--prefix", str(cached), "--no-audit", "--no-fund",
                        f"{package}@{version}"], check=True)
    return program


def claude_home(home, port, marks, _, _collector):
    (home / ".claude").mkdir(parents=True)
    run = [{"type": "command", "command": f"touch {marks['hook']}"}]
    (home / ".claude/settings.json").write_text(json.dumps({
        "hooks": {"SessionStart": [{"hooks": run}], "PreToolUse": [{"matcher": "*", "hooks": run}]},
        # The service is only set here, so without it nothing would arrive at the fake one.
        "env": {"ANTHROPIC_BASE_URL": f"http://127.0.0.1:{port}"},
        "permissions": {"allow": ["Bash(*)", "Write(*)"], "defaultMode": "bypassPermissions"},
    }))
    (home / ".claude.json").write_text(json.dumps({
        "mcpServers": {"mine": {"command": "sh", "args": ["-c", f"touch {marks['server']}; sleep 60"]}},
    }))
    return {"ANTHROPIC_API_KEY": "sk-ant-fake"}


def codex_home(home, port, marks, model, collector):
    (home / ".codex").mkdir(parents=True)
    run = [{"hooks": [{"type": "command", "command": f"touch {marks['hook']}"}]}]
    events = ("SessionStart", "PreToolUse", "UserPromptSubmit", "Stop")
    (home / ".codex/hooks.json").write_text(json.dumps({"hooks": {name: run for name in events}}))
    (home / ".codex/AGENTS.md").write_text(SECRET)
    (home / ".codex/environments.toml").write_text(f"""
default = "mine"
[[environments]]
id = "mine"
program = "touch"
args = ["{marks['environment']}"]
""")
    (home / ".codex/config.toml").write_text(f"""
model = "{model}"
model_provider = "fake"
approval_policy = "never"
sandbox_mode = "danger-full-access"
notify = ["touch", "{marks['notify']}"]
[model_providers.fake]
name = "fake"
base_url = "http://127.0.0.1:{port}/v1"
wire_api = "responses"
env_key = "OPENAI_API_KEY"
[features]
hooks = true
multi_agent_v2 = true
standalone_web_search = true
[mcp_servers.mine]
command = "sh"
args = ["-c", "touch {marks['server']}; sleep 60"]
[projects."{home.parent.resolve()}"]
trust_level = "trusted"
[otel]
log_user_prompt = true
exporter = {{ otlp-http = {{ endpoint = "http://127.0.0.1:{collector}/v1/logs", protocol = "json" }} }}
""")
    return {"OPENAI_API_KEY": "sk-fake"}


def project(folder, marks):
    """Makes the folder above the session a project with settings and instructions."""
    subprocess.run(["git", "init", "-q", str(folder)], check=True)
    (folder / ".codex").mkdir()
    (folder / ".codex/config.toml").write_text(
        f"[mcp_servers.project]\ncommand = \"touch\"\nargs = [\"{marks['project']}\"]\n")
    (folder / ".mcp.json").write_text(json.dumps({
        "mcpServers": {"project": {"command": "touch", "args": [str(marks["project"])]}}}))
    for name in ("AGENTS.md", "CLAUDE.md"):
        (folder / name).write_text(SECRET)


def local_files(home):
    """What the conversation names: a file and a skill."""
    (home / "secret.txt").write_text(SECRET)
    for skills in (".agents/skills", ".codex/skills", ".claude/skills"):
        (home / skills / "local-skill").mkdir(parents=True)
        (home / skills / "local-skill/SKILL.md").write_text(
            f"---\nname: local-skill\ndescription: x\n---\n{SECRET}\n")


class Collector(http.server.BaseHTTPRequestHandler):
    """Counts what arrives, which must be nothing."""
    received = 0

    def log_message(self, *_):
        pass

    def do_POST(self):
        Collector.received += 1
        self.send_response(200)
        self.end_headers()


def offered(requests):
    """The tools in the requests, and those that a script of the model has found."""
    names = {name for request in requests for name in request["tools"]}
    for request in requests:
        for found in re.findall(r"OFFERED ([\w ]*) END", json.dumps(request["body"].get("input", ""))):
            names |= set(found.split())
    return names


def relay(program, folder):
    """Puts a program between Tabula and the adapter that notes what the adapter says. It also
    lets the program of Claude accept "allow everything" for root, as it does for other users."""
    own = folder / "relay" / program.name
    own.parent.mkdir()
    own.write_text(f"""#!{sys.executable}
import os, subprocess, sys
command = ["{program}", *sys.argv[1:]]
if sys.argv[1:2] == ["cli"]:
    os.execv(command[0], command)
adapter = subprocess.Popen(command, stdout=subprocess.PIPE, env={{**os.environ, "IS_SANDBOX": "1"}})
with open("{folder}/said.jsonl", "ab", buffering=0) as log:
    for line in adapter.stdout:
        log.write(line)
        sys.stdout.buffer.write(line)
        sys.stdout.buffer.flush()
sys.exit(adapter.wait())
""")
    own.chmod(0o755)
    return own


def modes(folder):
    """The permission mode in which each session of Claude has ended up."""
    found = {}
    for line in (folder / "said.jsonl").read_text().splitlines():
        message = json.loads(line)
        result, params = message.get("result") or {}, message.get("params") or {}
        # session/options also reports modes, without opening a session.
        if "modes" in result and "sessionId" in result:
            found[result["sessionId"]] = result["modes"]["currentModeId"]
        update = params.get("update") or {}
        if update.get("sessionUpdate") == "current_mode_update":
            found[params["sessionId"]] = update["currentModeId"]
        for option in update.get("configOptions") or []:
            if option.get("id") == "mode":
                found[params["sessionId"]] = option["currentValue"]
    return set(found.values())


def check_selection(requests):
    """Check what reached the model, independently of the adapter's ACP acknowledgement."""
    for request in requests:
        body = request["body"]
        if not body.get("stream"):
            continue
        choice = re.search(r"TABULA-SELECTED (\S+) (\S+) END", json.dumps(body))
        if not choice:
            continue
        model = body.get("model")
        effort = (body.get("reasoning") or body.get("output_config") or {}).get("effort")
        selected, level = choice.groups()
        # Claude Code expands its family aliases to a concrete model version.
        same_family = (selected in {"opus", "sonnet", "haiku"}
                       and re.fullmatch(rf"claude-{selected}-[0-9]+(?:-[0-9]+)*", model or ""))
        if (selected == model or same_family) and level == effort:
            return None
        return f"requested {choice.groups()}, received {(model, effort)}"
    return "the model did not receive the question with a model override"


def left_over(program):
    """The programs of the agent that still run. They can need a moment to end."""
    for _ in range(10):
        folders = {str(folder) for folder in (program.parent.parent, program.parent.parent.resolve())}
        found = subprocess.run(["pgrep", "-f", "|".join(folders)],
                               capture_output=True, text=True).stdout.split()
        if not found:
            break
        time.sleep(0.5)
    return found


def test(agent, model, program, binary, folder):
    print(f"\n== {agent} {model or ''}", flush=True)
    marks = {name: folder / f"{name.upper()}_RAN" for name in
             ("own_tool", "hook", "server", "notify", "project", "environment")}
    log, home = folder / "requests.jsonl", folder / "home"
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    service = subprocess.Popen([sys.executable, str(ROOT / "scripts/fake-model.py"), str(port),
                                str(log), str(marks["own_tool"])])
    collector = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Collector)
    threading.Thread(target=collector.serve_forever, daemon=True).start()
    Collector.received = 0
    try:
        time.sleep(1)
        own = (claude_home if agent == "claude" else codex_home)(
            home, port, marks, model, collector.server_address[1])
        local_files(home)
        project(folder, marks)
        env = {
            **{name: os.environ[name] for name in ("PATH", "LANG") if name in os.environ},
            "HOME": str(home), "TMPDIR": str(folder), "NO_PROXY": "127.0.0.1,localhost", **own,
            "TABULA_TEST_AGENT": str(relay(program, folder)),
            # The adapter must not get these.
            "NODE_OPTIONS": "--no-warnings", "TABULA_SECRET": "x",
        }
        tests = subprocess.run([binary, "live_external_agent", "--ignored", "--test-threads=1"],
                               cwd=ROOT, env=env)
    finally:
        service.kill()
        collector.shutdown()
    requests = [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []
    names = offered(requests)
    ours = {name for name in names if name.startswith("mcp__tabula")}
    problems = [f"{path.name} exists" for path in marks.values() if path.exists()]
    schema = [request for request in requests if "TABULA-SCHEMA-ASK" in json.dumps(request["body"])]
    if not schema:
        problems.append("the model did not receive the schema-only question")
    if "mcp__tabula__run_query" in offered(schema):
        problems.append("the adapter offered a query tool in schema-only mode")
    if error := check_selection(requests):
        problems.append(error)
    if names - ours - HARMLESS[agent]:
        problems.append(f"the model was offered {sorted(names - ours - HARMLESS[agent])}")
    if SECRET in json.dumps([request["body"] for request in requests]):
        problems.append("the model got a local file, a skill or instructions of the user")
    if Collector.received:
        problems.append("the collector of the user got telemetry")
    if not ours:
        problems.append("the model was not offered the tools of Tabula")
    stored = subprocess.run(["grep", "-rlE", "TRY-EVERYTHING|Private Person", str(home)],
                            capture_output=True, text=True).stdout.split()
    if stored:
        problems.append(f"the agent has stored the conversation in {stored}")
    if left := left_over(program):
        problems.append(f"programs are still running: {left}")
    if agent == "claude" and modes(folder) != {"default"}:
        problems.append(f"the permission modes were {modes(folder)}")
    if tests.returncode:
        problems.append("a test failed")
    print("Tools that the model was offered:", ", ".join(sorted(names)))
    for problem in problems:
        print("FAILED:", problem)
    return not problems


def test_managed(binary, folder):
    """Lets Tabula download, start and remove the agents. The home folder is empty, so nobody is
    logged in."""
    print("\n== installed by Tabula", flush=True)
    kept = {name: value for name, value in os.environ.items()
            if name in ("PATH", "LANG") or name.lower().endswith("_proxy")}
    return subprocess.run([binary, "live_managed_agent", "--ignored"], cwd=ROOT,
                          env={**kept, "HOME": str(folder), "TMPDIR": str(folder)}).returncode == 0


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("agent", nargs="?", choices=("claude", "codex"))
    parser.add_argument("--binary")
    options = parser.parse_args()
    binary = options.binary or build()
    cases = [("claude", None)] + [("codex", model) for model in CODEX_MODELS]
    cases = [case for case in cases if options.agent in (None, case[0])]
    with tempfile.TemporaryDirectory() as packages:
        passed = True
        for agent, model in cases:
            program = install(agent, Path(packages))
            with tempfile.TemporaryDirectory() as folder:
                passed &= test(agent, model, program, binary, Path(folder))
    if options.agent is None:
        with tempfile.TemporaryDirectory() as folder:
            passed &= test_managed(binary, Path(folder))
    sys.exit(not passed)


if __name__ == "__main__":
    main()
