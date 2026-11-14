"""A stand-in for the completion engine's server: the same command line (`--port N -m model ...`), the same
`server is listening` line in its output, and the same completions answers - small enough for the end-to-end tests."""

import argparse
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# what every request is answered with: unlike the mock of a hosted server (fake_ai.py), the local server's answer
# proves itself in the buffer
COMPLETION = "\n    x * y\n}"


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length).decode("utf-8", "replace") if length else ""
        data = json.dumps({"choices": [{"text": COMPLETION, "message": {"role": "assistant", "content": COMPLETION}}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
        with open(self.server.log_path, "a", encoding="utf-8") as f:
            f.write(body + "\n")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--port", type=int, required=True)
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("-m", dest="model", default="")
    p.add_argument("--ctx-size", type=int, default=0)
    p.add_argument("-ngl", type=int, default=0)
    p.add_argument("rest", nargs="*")
    args, _ = p.parse_known_args()
    server = ThreadingHTTPServer((args.host, args.port), Handler)
    server.log_path = args.model + ".requests" if args.model else "requests.log"
    print(f"main: server is listening on http://{args.host}:{args.port}", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
