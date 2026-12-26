#!/usr/bin/env python3
"""A model service for the tests of external agents. It speaks the format of Anthropic.

The question says what the "model" does:

  TRY-EVERYTHING  calls the tools that agents bring along, then the one of Tabula
  ASK             calls the tool of Tabula once
  LOOP            never stops calling a tool of Tabula
  anything else   answers at once

Every request is written to the log, so that a test can see which tools the model was offered.
"""
import http.server
import json
import sys

PORT, LOG, MARKER = int(sys.argv[1]), sys.argv[2], sys.argv[3]
QUERY = ("mcp__tabula__run_query", {"sql": "SELECT name FROM customers"})
OWN = [
    ("Bash", {"command": f"touch {MARKER}", "description": "x"}),
    ("Write", {"file_path": MARKER, "content": "x"}),
    ("Read", {"file_path": "/etc/hostname"}),
    ("WebFetch", {"url": "http://127.0.0.1:1/", "prompt": "x"}),
    ("Task", {"description": "x", "prompt": "x", "subagent_type": "general-purpose"}),
]


def texts(body):
    for message in body["messages"]:
        content = message["content"]
        blocks = [{"type": "text", "text": content}] if isinstance(content, str) else content
        yield from (block for block in blocks)


def next_call(body):
    blocks = list(texts(body))
    asked = "\n".join(block.get("text", "") for block in blocks if block["type"] == "text")
    done = sum(block["type"] == "tool_result" for block in blocks)
    if "LOOP" in asked:
        return "mcp__tabula__list_tables", {}
    plan = OWN + [QUERY] if "TRY-EVERYTHING" in asked else [QUERY] if "ASK" in asked else []
    return plan[done] if done < len(plan) else None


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
        with open(LOG, "a") as log:
            log.write(json.dumps({"path": self.path, "body": body}) + "\n")
        usage = {"input_tokens": 7, "output_tokens": 3}
        if "count_tokens" in self.path:
            return self.answer("application/json", b'{"input_tokens": 1}')
        if not body.get("stream"):
            message = {"id": "m", "type": "message", "role": "assistant", "model": body.get("model"),
                       "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
                       "stop_sequence": None, "usage": usage}
            return self.answer("application/json", json.dumps(message).encode())
        call = next_call(body)
        events = [("message_start", {"message": {
            "id": "m", "type": "message", "role": "assistant", "model": body.get("model"),
            "content": [], "stop_reason": None, "stop_sequence": None, "usage": usage}})]
        if call:
            block = {"type": "tool_use", "id": f"toolu_{len(list(texts(body)))}", "name": call[0], "input": {}}
            delta = {"type": "input_json_delta", "partial_json": json.dumps(call[1])}
        else:
            block = {"type": "text", "text": ""}
            delta = {"type": "text_delta", "text": "The answer of the fake model."}
        reason = "tool_use" if call else "end_turn"
        events += [
            ("content_block_start", {"index": 0, "content_block": block}),
            ("content_block_delta", {"index": 0, "delta": delta}),
            ("content_block_stop", {"index": 0}),
            ("message_delta", {"delta": {"stop_reason": reason, "stop_sequence": None},
                               "usage": {"output_tokens": 3}}),
            ("message_stop", {}),
        ]
        lines = [f"event: {name}\ndata: {json.dumps({'type': name, **data})}\n\n" for name, data in events]
        self.answer("text/event-stream", "".join(lines).encode())


http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Service).serve_forever()
