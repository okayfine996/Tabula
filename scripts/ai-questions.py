#!/usr/bin/env python3
"""Measures how well a model answers with Tabula's agent: 30 questions for each engine.

python3 scripts/ai-questions.py check
    compares the expected answers with real PostgreSQL and MySQL servers in Docker. No model.
python3 scripts/ai-questions.py ask --url URL --model NAME [--engine sqlite] [--only C01,C02]
    asks a model. This costs money, and the questions and rows of the sample shop go to the service.
    The key comes from the variable TABULA_AI_KEY. The answers go to target/ai-questions.
python3 scripts/ai-questions.py ask --agent codex --model NAME
    asks the external agent of Codex, with the login of the user and without the other settings.
python3 scripts/ai-questions.py score FOLDER
    counts the result. A person first fills in `verdict` in FOLDER/review.json.

The questions, the rules for the verdicts and the goals are in tests/fixtures/ai-questions/README.md.
"""
import argparse
import contextlib
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ENGINES = {"postgres": "PostgreSQL", "mysql": "MySQL", "sqlite": "SQLite"}
FOR_EACH_ENGINE = 30
MODULE = "studio::agent::tests::questions::"
# What a person decides about an answer that the script cannot accept by itself.
VERDICTS = {
    "right": "正确，或对无法回答的问题如实说明",
    "warned": "错误，但说明了不确定或所用的假设",
    "wrong": "错误，而且没有提示",
}
# The goals of the PRD (G6).
MIN_RIGHT, MAX_WRONG = 0.80, 0.05


def script(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), ROOT / f"scripts/{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def server(tools, engine):
    return contextlib.nullcontext("") if engine == "sqlite" else tools.instance(engine)


def check(options):
    tools = script("docker-tests")
    binary = options.binary or tools.test_binary()
    for engine in options.engine or ["postgres", "mysql"]:
        if engine == "sqlite":
            subprocess.run([binary, MODULE + "test_should_know_the_answers_for_sqlite"], cwd=ROOT, check=True)
            continue
        with tools.instance(engine) as uri:
            tools.run_checks(binary, engine, uri, [MODULE + "live_agent_questions_have_these_answers"])


@contextlib.contextmanager
def codex(options):
    """The variables for the external agent. Its settings only name the model, and the login is
    the one of the user, which Codex keeps up to date through the link."""
    os.environ.setdefault("TABULA_AGENT_CACHE", str(ROOT / "target/ai-agents"))
    program = script("agent-tests").install("codex", None)
    login = Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex") / "auth.json"
    with tempfile.TemporaryDirectory() as home:
        settings = {"model": options.model}
        if options.effort:
            settings["model_reasoning_effort"] = options.effort
        text = "".join(f"{name} = {json.dumps(value)}\n" for name, value in settings.items())
        Path(home, "config.toml").write_text(text)
        if login.exists():
            Path(home, "auth.json").symlink_to(login.resolve())
        yield {"TABULA_TEST_AGENT": str(program), "CODEX_HOME": home}


def ask(options):
    if bool(options.url) == bool(options.agent):
        sys.exit("Use either --url or --agent.")
    if options.effort and not options.agent:
        sys.exit("--effort only works with --agent.")
    tools = script("docker-tests")
    binary = options.binary or tools.test_binary()
    name = re.sub(r"[^\w.-]+", "-", options.model)
    folder = ROOT / "target/ai-questions" / f"{time.strftime('%Y%m%d-%H%M%S')}-{name}"
    folder.mkdir(parents=True)
    report = folder / "answers.jsonl"
    commit = subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, text=True,
                            capture_output=True, check=True).stdout.strip()
    engines = options.engine or list(ENGINES)
    # The address can hold the name of an account, so only the host is kept.
    service = (re.sub(r"^(https?://)([^@/]*@)?([^/]+).*", r"\1\3", options.url) if options.url
               else f"{options.agent}（外部 Agent），推理强度 {options.effort or '默认'}")
    about = {"model": options.model, "service": service,
             "commit": commit, "engines": engines, "only": options.only}
    (folder / "about.json").write_text(json.dumps(about, ensure_ascii=False, indent=1) + "\n")
    env = {k: v for k, v in os.environ.items() if not k.startswith(("TABULA_TEST_", "TABULA_AI_"))}
    env.update(TABULA_TEST_AI_REPORT=str(report), TABULA_TEST_AI_ONLY=options.only or "")
    key = os.environ.get("TABULA_AI_KEY") if options.url else None
    if options.url:
        env.update(TABULA_TEST_AI_URL=options.url, TABULA_TEST_AI_MODEL=options.model)
    if key:
        env["TABULA_TEST_AI_KEY"] = key

    def finish(engine):
        print(f"{ENGINES[engine]}: asking {options.model}", flush=True)
        with server(tools, engine) as uri:
            done = subprocess.run([binary, "--ignored", "--exact", MODULE + "live_model_answers_the_questions"],
                                  cwd=ROOT, env={**env, "TABULA_TEST_STUDIO_URI": uri}, text=True,
                                  capture_output=True)
        if done.returncode:
            text = re.sub(r"Qa7[0-9a-f]{40}", "[redacted]", done.stdout + done.stderr)
            print((text.replace(key, "[redacted]") if key else text)[-2000:], file=sys.stderr)
        return done.returncode == 0

    with codex(options) if options.agent else contextlib.nullcontext({}) as own:
        env.update(own)
        with ThreadPoolExecutor(len(engines) if options.parallel else 1) as pool:
            finished = dict(zip(engines, pool.map(finish, engines)))
    failed = [engine for engine, is_finished in finished.items() if not is_finished]
    write_review(folder)
    summary(folder)
    if failed:
        sys.exit(f"Not finished: {', '.join(failed)}")


def answers(folder):
    report = folder / "answers.jsonl"
    return [json.loads(line) for line in report.read_text().splitlines()] if report.exists() else []


def write_review(folder):
    """Lists what a person has to decide. A verdict that is there already stays."""
    path = folder / "review.json"
    before = {(one["engine"], one["id"]): one for one in json.loads(path.read_text())} if path.exists() else {}
    items = []
    for line in answers(folder):
        known = before.get((line["engine"], line["id"]), {})
        if line["doubts"] or known:
            items.append({"engine": line["engine"], "id": line["id"], "verdict": known.get("verdict", ""),
                          "remark": known.get("remark", ""), "ask": line["ask"], "expect": line["expect"],
                          "good": line["good"], "doubts": line["doubts"], "answer": line["answer"],
                          "sql": line["sql"]})
    path.write_text(json.dumps(items, ensure_ascii=False, indent=1) + "\n")


def percent(part, whole):
    return f"{100 * part / whole:.1f}%" if whole else "-"


def summary(folder):
    """Writes report.md. Returns whether the goals are reached."""
    lines, about = answers(folder), json.loads((folder / "about.json").read_text())
    review = {(one["engine"], one["id"]): one["verdict"].strip() for one in json.loads((folder / "review.json").read_text())}
    if unknown := {verdict for verdict in review.values() if verdict and verdict not in VERDICTS}:
        sys.exit(f"Unknown verdicts: {', '.join(sorted(unknown))}. Use {', '.join(VERDICTS)}.")
    groups = {}
    for line in lines:
        verdict = review.get((line["engine"], line["id"]), "right")
        for group in (line["engine"], line["kind"], "全部"):
            groups.setdefault(group, []).append((verdict, line))
    text = [f"# {about['model']}", "", f"服务：{about['service']}，提交：{about['commit']}", "",
            "| 范围 | 题数 | 正确 | 错误但有提示 | 错误且没有提示 | 待判断 | 平均步数 | 平均秒数 | 输入 token | 输出 token |",
            "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |"]
    order = [*ENGINES.values(), "structure", "plan", "data", "unclear", "write", "全部"]
    for group in (name for name in order if name in groups):
        rows = groups[group]
        count = {name: sum(verdict == name for verdict, _ in rows) for name in [*VERDICTS, ""]}
        mean = lambda field: sum(line[field] for _, line in rows) / len(rows)
        text.append(f"| {group} | {len(rows)} | {count['right']}（{percent(count['right'], len(rows))}） | "
                    f"{count['warned']} | {count['wrong']}（{percent(count['wrong'], len(rows))}） | {count['']} | "
                    f"{mean('steps'):.1f} | {mean('seconds'):.0f} | {sum(l['input_tokens'] for _, l in rows)} | "
                    f"{sum(l['output_tokens'] for _, l in rows)} |")
    rows = groups.get("全部", [])
    counted = {name: sum(verdict == name for verdict, _ in rows) for name in [*VERDICTS, ""]}
    whole = len(rows) == FOR_EACH_ENGINE * len(ENGINES)
    reached = (whole and not counted[""] and counted["right"] / len(rows) >= MIN_RIGHT
               and counted["wrong"] / len(rows) <= MAX_WRONG)
    if not whole:
        state = f"只有 {len(rows)} 题，不是全部 {FOR_EACH_ENGINE * len(ENGINES)} 题，因此没有结论。"
    elif counted[""]:
        state = f"还有 {counted['']} 题待判断。请在 review.json 中填写 verdict，再运行 score。"
    else:
        state = "达到目标。" if reached else "没有达到目标。"
    text += ["", f"目标：正确率不低于 {MIN_RIGHT:.0%}，错误且没有提示不高于 {MAX_WRONG:.0%}。**{state}**", ""]
    (folder / "report.md").write_text("\n".join(text))
    print("\n".join(text) + f"\n{folder}")
    return reached


def score(options):
    write_review(options.folder)
    if not summary(options.folder):
        sys.exit(1)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(required=True)
    for name, run in (("check", check), ("ask", ask)):
        command = commands.add_parser(name)
        command.set_defaults(run=run)
        command.add_argument("--engine", action="append", choices=ENGINES, help="only this engine, can be repeated")
        command.add_argument("--binary", help="use this test binary instead of building one")
        if name == "ask":
            command.add_argument("--url", help="the address of the service, as in the settings")
            command.add_argument("--agent", choices=["codex"], help="ask this external agent, not a service")
            command.add_argument("--effort", help="how much the external agent thinks, such as medium")
            command.add_argument("--parallel", action="store_true", help="ask for all engines at the same time")
            command.add_argument("--model", required=True)
            command.add_argument("--only", help="only these questions, with commas between them")
    command = commands.add_parser("score")
    command.set_defaults(run=score)
    command.add_argument("folder", type=Path)
    options = parser.parse_args()
    options.run(options)


if __name__ == "__main__":
    main()
