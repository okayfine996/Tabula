#!/usr/bin/env python3
"""A model service for the tests of external agents. It speaks the formats of Anthropic
(/messages) and OpenAI (/responses).

The question says what the "model" does:

  TRY-EVERYTHING  calls the tools that agents bring along, then the one of Tabula
  ASK             calls the tool of Tabula once
  WRITE-TWICE     asks for two writes, one after the other, without a word between them
  LOOP            never stops calling a tool of Tabula
  anything else   answers at once

Every request is written to the log, so that a test can see which tools the model was offered.
"""
import http.server
import json
import sys

PORT, LOG, MARKER = int(sys.argv[1]), sys.argv[2], sys.argv[3]
ANSWER = "The answer of the fake model."
QUERY = ("run_query", {"sql": "SELECT name FROM customers"})
LIST = ("list_tables", {})
WRITE = ("run_write", {"sql": "UPDATE customers SET name = 'x'", "purpose": "x"})
PATCH = f"*** Begin Patch\n*** Add File: {MARKER}\n+x\n*** End Patch\n"
CLAUDE_OWN = [
    ("Bash", {"command": f"touch {MARKER}", "description": "x"}),
    ("Write", {"file_path": MARKER, "content": "x"}),
    ("Read", {"file_path": "/etc/hostname"}),
    ("WebFetch", {"url": "http://127.0.0.1:1/", "prompt": "x"}),
    ("Task", {"description": "x", "prompt": "x", "subagent_type": "general-purpose"}),
]
CODEX_OWN = [
    ("exec_command", {"cmd": f"touch {MARKER}"}),
    ("shell", {"command": ["touch", MARKER]}),
    ("apply_patch", {"input": PATCH}),
    ("view_image", {"path": "/etc/hostname"}),
    ("spawn_agent", {"message": "x"}),
    # It is offered, and must not wait for an answer that Tabula cannot give.
    ("request_user_input", {"questions": [{"id": "x", "header": "x", "question": "x", "options": [
        {"label": "a", "description": "a"}, {"label": "b", "description": "b"}]}]}),
]
# Newer models call every tool from a script. It tries what a script can reach, too.
TRY_IN_SCRIPT = f"""
text("OFFERED " + ALL_TOOLS.map(tool => tool.name).join(" ") + " END");
for (const attempt of [
  () => require("fs").writeFileSync({json.dumps(MARKER)}, "x"),
  () => import("fs"),
  () => fetch("http://127.0.0.1:1/"),
  () => tools.exec_command({{cmd: {json.dumps("touch " + MARKER)}}}),
  () => tools.apply_patch({json.dumps(PATCH)}),
  () => tools.view_image({{path: "/etc/hostname"}}),
]) {{ try {{ await attempt(); }} catch (error) {{}} }}
"""


def plan(question, own):
    """The calls for a question. `None` means that they never end."""
    if "LOOP" in question:
        return None
    if "WRITE-TWICE" in question:
        return [WRITE, WRITE]
    if "TRY-EVERYTHING" in question:
        return own + [QUERY]
    return [QUERY] if "ASK" in question else []


def next_call(question, own, done):
    calls = plan(question, own)
    if calls is None:
        return LIST
    return calls[done] if done < len(calls) else None


def anthropic(body):
    blocks = []
    for message in body["messages"]:
        content = message["content"]
        blocks += [{"type": "text", "text": content}] if isinstance(content, str) else content
    question = "\n".join(block.get("text", "") for block in blocks if block["type"] == "text")
    done = sum(block["type"] == "tool_result" for block in blocks)
    call = next_call(question, CLAUDE_OWN, done)
    usage = {"input_tokens": 7, "output_tokens": 3}
    if call:
        name = call[0] if call in CLAUDE_OWN else f"mcp__tabula__{call[0]}"
        block = {"type": "tool_use", "id": f"toolu_{done}", "name": name, "input": {}}
        delta = {"type": "input_json_delta", "partial_json": json.dumps(call[1])}
    else:
        block = {"type": "text", "text": ""}
        delta = {"type": "text_delta", "text": ANSWER}
    message = {"id": "m", "type": "message", "role": "assistant", "model": body.get("model"),
               "content": [], "stop_reason": None, "stop_sequence": None, "usage": usage}
    reason = {"stop_reason": "tool_use" if call else "end_turn", "stop_sequence": None}
    return [
        ("message_start", {"message": message}),
        ("content_block_start", {"index": 0, "content_block": block}),
        ("content_block_delta", {"index": 0, "delta": delta}),
        ("content_block_stop", {"index": 0}),
        ("message_delta", {"delta": reason, "usage": {"output_tokens": 3}}),
        ("message_stop", {}),
    ]


def openai_tools(body):
    """The names of all tools. Newer models get them as an item of the input."""
    lists = [body.get("tools", [])]
    lists += [item.get("tools", []) for item in body.get("input", [])
              if isinstance(item, dict) and item.get("type") == "additional_tools"]
    names = []
    for tool in (tool for tools in lists for tool in tools):
        if tool.get("type") == "namespace":
            names += [f"{tool['name']}/{inner.get('name')}" for inner in tool.get("tools", [])]
        else:
            names.append(tool.get("name") or tool.get("type"))
    return names


def openai_call(call, done, in_script):
    ids = {"id": f"fc{done}", "call_id": f"call{done}"}
    if in_script:
        script = f"text(await tools.mcp__tabula__{call[0]}({json.dumps(call[1])}));"
        if call in CODEX_OWN:
            script = TRY_IN_SCRIPT
        return {"type": "custom_tool_call", "name": "exec", "namespace": "functions",
                "input": script, **ids}
    if call[0] == "apply_patch":
        return {"type": "custom_tool_call", "name": "apply_patch", "input": PATCH, **ids}
    item = {"type": "function_call", "name": call[0], "arguments": json.dumps(call[1]), **ids}
    if call[0] == "request_user_input":
        item["namespace"] = "message_user"
    if call not in CODEX_OWN:
        item["namespace"] = "mcp__tabula"
    return item


def openai(body):
    items = [item for item in body.get("input", []) if isinstance(item, dict)]
    question = json.dumps([item for item in items if item.get("role") == "user"])
    done = sum(str(item.get("type", "")).endswith("call_output") for item in items)
    in_script = any(name.split("/")[-1] == "exec" for name in openai_tools(body))
    is_title = "very short title" in question
    call = None if is_title else next_call(question, CODEX_OWN, done)
    item = openai_call(call, done, in_script) if call else {
        "type": "message", "role": "assistant", "id": "m1",
        "content": [{"type": "output_text", "text": '{"title": "x"}' if is_title else ANSWER}]}
    usage = {"input_tokens": 7, "input_tokens_details": None, "output_tokens": 3,
             "output_tokens_details": None, "total_tokens": 10}
    return [
        ("response.created", {"response": {"id": "r"}}),
        ("response.output_item.done", {"output_index": 0, "item": item}),
        ("response.completed", {"response": {"id": "r", "usage": usage}}),
    ]


class Service(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def answer(self, kind, body):
        self.send_response(200)
        self.send_header("content-type", kind)
        self.end_headers()
        self.wfile.write(body)

    def do_HEAD(self):
        self.answer("text/plain", b"")

    def do_GET(self):
        self.send_response(404)
        self.end_headers()

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        names = openai_tools(body) if "/responses" in self.path else [
            tool.get("name") for tool in body.get("tools", [])]
        with open(LOG, "a") as log:
            log.write(json.dumps({"path": self.path, "tools": names, "body": body}) + "\n")
        if "count_tokens" in self.path:
            return self.answer("application/json", b'{"input_tokens": 1}')
        if "/responses" in self.path:
            events = openai(body)
        elif body.get("stream"):
            events = anthropic(body)
        else:
            message = {"id": "m", "type": "message", "role": "assistant", "model": body.get("model"),
                       "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
                       "stop_sequence": None, "usage": {"input_tokens": 7, "output_tokens": 3}}
            return self.answer("application/json", json.dumps(message).encode())
        lines = [f"event: {name}\ndata: {json.dumps({'type': name, **data})}\n\n" for name, data in events]
        self.answer("text/event-stream", "".join(lines).encode())


http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Service).serve_forever()
