"""A stand-in for a model: answers every call. A user message with RUN<<command>> is answered with that command first.
Writes one line per call to calls.log: the last user message and whether the first one is still in the request."""
import json, re, sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def reply(self, o):
        b = json.dumps(o).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def do_GET(self):
        self.reply({"object": "list", "data": []})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("content-length") or 0)))
        text = lambda m: m["content"] if isinstance(m.get("content"), str) else json.dumps(m.get("content"))
        ms = body["messages"]
        last = max(i for i, m in enumerate(ms) if m["role"] == "user")
        with open(sys.argv[2], "a") as f:
            f.write(json.dumps({"last": text(ms[last])[:120], "first_kept": any("FIRST" in text(m) for m in ms)}) + "\n")
        run = re.search(r"RUN<<(.*?)>>", text(ms[last]))
        msg = {"role": "assistant", "content": "ok\n\nnext wake: none (reason: done)"}
        if run and not any(m["role"] == "assistant" for m in ms[last + 1:]):
            msg = {"role": "assistant", "content": "", "tool_calls": [{"id": "c%d" % len(ms), "type": "function", "function": {"name": "bash", "arguments": json.dumps({"command": run[1]})}}]}
        self.reply({"id": "x", "model": body.get("model"), "choices": [{"index": 0, "message": msg, "finish_reason": "stop"}], "usage": {"prompt_tokens": 9, "completion_tokens": 9}})


ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
