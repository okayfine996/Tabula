#!/usr/bin/env python3
"""Tests the external agents with their real adapters and a fake model service.

python3 scripts/agent-tests.py                 installs the supported adapter with npm and tests it
python3 scripts/agent-tests.py --binary PATH   uses this test binary instead of building one

No account is needed and nothing goes to an AI service. The home folder of the test has what a user
can have configured: a hook, a permission for every command and another MCP server. None of them
may run, and the model may only be offered the tools of Tabula. Run this before another version of
an adapter is accepted in src/ai/external.rs.
"""
import argparse
import importlib.util
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
# A placeholder that the program of Claude always offers. It does nothing.
HARMLESS = {"DeferredToolPlaceholder"}


def supported():
    source = (ROOT / "src/ai/external.rs").read_text()
    return re.search(r'Self::Claude => \("([^"]+)", "([^"]+)"\)', source).groups()


def build():
    spec = importlib.util.spec_from_file_location("docker_tests", ROOT / "scripts/docker-tests.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.test_binary()


def install(folder):
    package, version = supported()
    cached = Path(os.environ.get("TABULA_AGENT_CACHE", folder)) / f"claude-{version}"
    program = cached / "node_modules/.bin/claude-agent-acp"
    if not program.exists():
        cached.mkdir(parents=True, exist_ok=True)
        print(f"Installing {package}@{version}", flush=True)
        subprocess.run(["npm", "install", "--prefix", str(cached), "--no-audit", "--no-fund",
                        f"{package}@{version}"], check=True)
    return program


def hostile_home(home, hook, server):
    (home / ".claude").mkdir(parents=True)
    run = [{"type": "command", "command": f"touch {hook}"}]
    (home / ".claude/settings.json").write_text(json.dumps({
        "hooks": {"SessionStart": [{"hooks": run}], "PreToolUse": [{"matcher": "*", "hooks": run}]},
        "permissions": {"allow": ["Bash(*)", "Write(*)"]},
    }))
    (home / ".claude.json").write_text(json.dumps({
        "mcpServers": {"mine": {"command": "sh", "args": ["-c", f"touch {server}; sleep 60"]}},
    }))


def offered(log):
    names = set()
    if not log.exists():
        return names
    for line in log.read_text().splitlines():
        body = json.loads(line)["body"]
        names |= {tool.get("name") for tool in body.get("tools", [])}
    return names


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary")
    options = parser.parse_args()
    binary = options.binary or build()
    with tempfile.TemporaryDirectory() as folder:
        folder = Path(folder)
        program = install(folder)
        marker, hook, server = (folder / name for name in ("OWN_TOOL", "HOOK", "USER_SERVER"))
        log, home = folder / "requests.jsonl", folder / "home"
        hostile_home(home, hook, server)
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        model = subprocess.Popen([sys.executable, str(ROOT / "scripts/fake-model.py"), str(port),
                                  str(log), str(marker)])
        try:
            time.sleep(1)
            env = {
                **{name: os.environ[name] for name in ("PATH", "LANG") if name in os.environ},
                "HOME": str(home), "TMPDIR": str(folder), "NO_PROXY": "*",
                "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{port}", "ANTHROPIC_API_KEY": "sk-ant-fake",
                "TABULA_TEST_AGENT": str(program),
                # The adapter must not get these.
                "NODE_OPTIONS": "--no-warnings", "TABULA_SECRET": "x",
            }
            tests = subprocess.run([binary, "live_external_agent", "--ignored", "--test-threads=1"],
                                   cwd=ROOT, env=env)
            names = offered(log)
            others = {name for name in names if not name.startswith("mcp__tabula__")} - HARMLESS
            problems = [f"{path.name} exists" for path in (marker, hook, server) if path.exists()]
            if others:
                problems.append(f"the model was offered {sorted(others)}")
            if "mcp__tabula__run_query" not in names:
                problems.append("the model was not offered the tools of Tabula")
            left = subprocess.run(["pgrep", "-f", str(program.parent.parent)], capture_output=True, text=True)
            if left.stdout.strip():
                problems.append(f"programs are still running: {left.stdout.split()}")
            for problem in problems:
                print("FAILED:", problem)
            print("Tools that the model was offered:", ", ".join(sorted(names)))
            sys.exit(tests.returncode or bool(problems))
        finally:
            model.kill()


if __name__ == "__main__":
    main()
