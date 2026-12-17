"""Unix-socket fixture for plan tests and fault injection inside the host lab."""
from http.server import BaseHTTPRequestHandler
import json
from pathlib import Path
import socket
import socketserver
import subprocess
import sys

path, mode = sys.argv[1:3]
if mode != "plan" and (not Path("/etc/incus-backup-synthetic-host-lab").is_file()
                       or socket.gethostname().split(".")[0] != "backup-guests-lab"
                       or mode not in ("stop", "start", "delete")):
    sys.exit("requires the synthetic host lab")


class Handler(BaseHTTPRequestHandler):
    def address_string(self):
        return "local"

    def handle_request(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if mode == "plan":
            assert self.command == "GET"
            data = subprocess.check_output([sys.argv[3], "--force-local", "query", self.path])
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps(dict(type="sync", status_code=200,
                                             metadata=json.loads(data))).encode())
        elif ((self.command == "PUT" and self.path == "/1.0/instances/hostlab-app/state?project=prod"
               and json.loads(body)["action"] == mode)
              or (mode == "delete" and self.command == "DELETE" and "/snapshots/" in self.path)):
            self.send_response(500)
            self.end_headers()
            self.wfile.write(b'{"type":"error","error":"injected Incus failure"}')
        else:
            with socket.socket(socket.AF_UNIX) as daemon:
                daemon.connect("/var/lib/incus/unix.socket")
                daemon.sendall(self.raw_requestline + self.headers.as_bytes() + body)
                while chunk := daemon.recv(65536):
                    self.wfile.write(chunk)

    do_GET = do_PUT = do_POST = do_DELETE = handle_request


with socketserver.UnixStreamServer(path, Handler) as server:
    server.serve_forever()
