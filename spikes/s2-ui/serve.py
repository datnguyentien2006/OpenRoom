#!/usr/bin/env python3
"""Static server for the S2 UI spike, plus POST /results collection.

Serves web/ (and the wasm-bindgen output at /pkg/) with the right MIME for
.wasm, keeps posted results in memory, and serves them back on GET /results
so the PowerShell harness can read them from Windows.
"""
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlparse, parse_qs

WEB = Path(__file__).parent / "web"
PKG = Path(__file__).parent / "pkg"

RESULTS = {}
LOCK = threading.Lock()

MIME = {
    ".wasm": "application/wasm",
    ".js": "text/javascript",
    ".html": "text/html; charset=utf-8",
    ".css": "text/css",
}


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):  # silence per-request noise
        pass

    def do_GET(self):
        url = urlparse(self.path)
        if url.path == "/results":
            with LOCK:
                body = json.dumps(RESULTS).encode()
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if url.path == "/healthz":
            self._reply(200, b"ok")
            return
        path = url.path.lstrip("/") or "index.html"
        if path.startswith("pkg/"):
            candidates = [PKG / path[4:]]
        else:
            candidates = [WEB / path, PKG / path]
        for f in candidates:
            if f.is_file():
                data = f.read_bytes()
                self.send_response(200)
                self.send_header("content-type", MIME.get(f.suffix, "application/octet-stream"))
                self.send_header("content-length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
                return
        self._reply(404, b"not found")

    def do_POST(self):
        url = urlparse(self.path)
        if url.path != "/results":
            self._reply(404, b"not found")
            return
        n = int(self.headers.get("content-length", 0))
        data = self.rfile.read(n)
        q = parse_qs(url.query)
        impl = q.get("impl", ["?"])[0]
        try:
            value = json.loads(data)
        except Exception:
            value = {"raw": data.decode("utf-8", "replace")}
        with LOCK:
            RESULTS[impl] = value
        print(f"[results] {impl}: recorded", flush=True)
        self._reply(200, b"ok")

    def _reply(self, code, body):
        self.send_response(code)
        self.send_header("content-type", "text/plain")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


if __name__ == "__main__":
    import sys
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8090
    print(f"serving {WEB} (+pkg) on :{port}", flush=True)
    ThreadingHTTPServer(("0.0.0.0", port), Handler).serve_forever()
