#!/usr/bin/env python3
"""Serve only the generated AERA test page and media, with single byte ranges."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import re
from urllib.parse import urlsplit


FILES = {
    "/": ("index.html", "text/html; charset=utf-8"),
    "/sync.mp4": ("sync.mp4", "video/mp4"),
    "/video.mp4": ("video.mp4", "video/mp4"),
    "/audio.mp4": ("audio.mp4", "audio/mp4"),
}


class MediaHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        self.serve_file(send_body=True)

    def do_HEAD(self):
        self.serve_file(send_body=False)

    def serve_file(self, send_body):
        entry = FILES.get(urlsplit(self.path).path)
        if entry is None:
            self.send_error(404)
            return
        name, mime = entry
        data = self.server.assets[name]
        size = len(data)
        start, end = 0, size - 1
        code = 200
        header = self.headers.get("Range") if send_body else None
        match = re.fullmatch(r"bytes=([0-9]{0,19})-([0-9]{0,19})", header or "", re.I)
        if match and any(match.groups()):
            first, last = match.groups()
            if first:
                start = int(first)
                if last:
                    end = min(end, int(last))
            else:
                start = max(0, size - int(last))
            code = 206 if start <= end else 416

        self.send_response(code)
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Type", mime)
        if code == 206:
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        elif code == 416:
            self.send_header("Content-Range", f"bytes */{size}")
        self.send_header("Content-Length", str(0 if code == 416 else end - start + 1))
        self.end_headers()
        if send_body and code != 416:
            try:
                self.wfile.write(memoryview(data)[start:end + 1])
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
                pass


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--bind", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8768)
    args = parser.parse_args()
    assets = {name: (args.directory / name).read_bytes() for name, _ in FILES.values()}
    with ThreadingHTTPServer((args.bind, args.port), MediaHandler) as server:
        server.assets = assets
        server.serve_forever()
