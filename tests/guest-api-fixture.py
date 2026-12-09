"""Synthetic Incus guest metadata for the persistence NixOS regression test."""
import http.server
import pathlib
import socketserver


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        sources = {
            "/1.0/meta-data": ("/run/fixture-name", "local-hostname: "),
            "/1.0/config/user.service.project": ("/run/fixture-project", ""),
        }
        if self.path not in sources:
            self.send_error(404)
            return
        path, prefix = sources[self.path]
        try:
            body = (prefix + pathlib.Path(path).read_text()).encode()
        except FileNotFoundError:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args):
        pass


pathlib.Path("/dev/incus").mkdir(exist_ok=True)
with socketserver.UnixStreamServer("/dev/incus/sock", Handler) as server:
    server.serve_forever()
