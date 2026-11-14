"""A small server for the AI completion tests: answers every completions request with a fixed continuation."""
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# what every request is answered with: the body of the function being typed (a continuation that starts on a new line)
COMPLETION = "\n    a + b\n}"


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        body = json.loads(self.rfile.read(length).decode("utf-8", "replace")) if length else {}
        answer = COMPLETION
        if "messages" in body:
            # a chat request: with no history the last ask is echoed; when the conversation comes back in,
            # the first ask of it is echoed, which only works if the history really rides along
            msgs = body["messages"]
            asks = [m["content"] for m in msgs if m.get("role") == "user"]
            answer = asks[0] if len(asks) > 1 else (asks[-1] if asks else COMPLETION)
        data = json.dumps({"choices": [{"text": answer, "message": {"role": "assistant", "content": answer}}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
        # what the IDE asked, for the tests to look at (never at the cost of the answer)
        try:
            with open(self.server.log_path, "w", encoding="utf-8") as f:
                json.dump({"prompt": body.get("prompt"), "model": body.get("model"), "stop": body.get("stop")}, f, ensure_ascii=False)
        except OSError:
            pass


class Server:
    def start(self, log_path):
        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        # the handler reaches it as `self.server` (the HTTP server, not this wrapper)
        self.httpd.log_path = log_path
        self.url = f"http://127.0.0.1:{self.httpd.server_address[1]}/v1"
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()
        return self

    def stop(self):
        self.httpd.shutdown()
        self.httpd.server_close()
