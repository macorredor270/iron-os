#!/usr/bin/env python3
"""Loopback web server for the tools test: Range, PUT, gzip and a redirect."""
import gzip, http.server, pathlib, sys


class Handler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, body=b"", **headers):
        self.send_response(status)
        for name, value in headers.items():
            self.send_header(name.replace("_", "-"), value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/moved":
            return self.reply(302, Location="/hello")
        if self.path == "/packed":
            return self.reply(200, gzip.compress(b"PACKED-HELLO\n"), Content_Encoding="gzip")
        start = self.headers.get("Range", "")
        if not start.startswith("bytes="):
            return super().do_GET()
        data = pathlib.Path(self.translate_path(self.path)).read_bytes()
        first = int(start[6:].rstrip("-"))
        if first >= len(data):
            return self.reply(416, Content_Range=f"bytes */{len(data)}")
        self.reply(206, data[first:], Content_Range=f"bytes {first}-{len(data) - 1}/{len(data)}")

    def do_PUT(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        self.reply(201, b"PUT-GOT " + body)


http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
