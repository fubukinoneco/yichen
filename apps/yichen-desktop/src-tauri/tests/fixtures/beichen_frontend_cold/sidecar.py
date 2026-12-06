"""Synthetic stdio peer; no application, identity, or production data imports."""

import argparse
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import socket
import sys
import threading


class Liveness(BaseHTTPRequestHandler):
    def do_GET(self):
        valid = (
            self.path == "/api/frontend/liveness"
            and self.headers.get("X-Yichen-Embed-Token") == "a" * 64
        )
        self.send_response(200 if valid else 403)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *_args):
        pass


def write_frame(frame):
    print(json.dumps(frame, separators=(",", ":")), flush=True)


def run():
    parser = argparse.ArgumentParser()
    parser.add_argument("--data-root", type=Path, required=True)
    parser.add_argument("--resource-root")
    parser.add_argument("--supervised-stdio", action="store_true")
    args = parser.parse_args()
    config = json.loads((args.data_root / "frontend-cold-fixture.json").read_text())
    server = ThreadingHTTPServer(("127.0.0.1", 0), Liveness)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    info = {
        "url": f"http://127.0.0.1:{server.server_port}/settings#access_token={'a' * 64}",
        "assistant_name": "synthetic-cold-frontend",
    }
    runtime_state = "awaiting_data"
    generation = None
    data_generation = None
    sequence = 0
    with socket.create_connection(("127.0.0.1", config["control_port"]), timeout=5) as control:
        control.settimeout(None)
        with control.makefile("rw", encoding="utf-8", newline="\n") as gate:
            gate.write(json.dumps({"event": "ready", "info": info}) + "\n")
            gate.flush()
            for line in sys.stdin:
                frame = json.loads(line)
                if frame["type"] == "shutdown":
                    return
                if frame["type"] == "hello":
                    write_frame({
                        "type": "hello_accepted", "protocol_version": 3,
                        "max_frame_bytes": 4194304, "max_request_bytes": 2097152,
                        "max_result_bytes": 4194304, "max_in_flight": 4,
                    })
                    continue
                assert frame["type"] == "request"
                operation = frame["operation"]
                request_id = frame["request_id"]
                if operation == "system.health":
                    payload = {
                        "protocol": "beichen-sidecar-bootstrap.v2",
                        "status": "ready" if runtime_state == "ready" else "core_ready",
                        "bootstrap_contract": "beichen.supervised.v1",
                        "worker_mode": "normal", "runtime_state": runtime_state,
                        "stage": f"fixture.{runtime_state}", "progress_sequence": sequence,
                        "worker_generation": generation, "data_generation": data_generation,
                        "incident_id": None, "diagnostic_code": None,
                        "effects_gate_enforced": runtime_state != "awaiting_data",
                        "effects_gate_state": "open" if runtime_state == "ready" else "closed",
                    }
                elif operation == "system.bootstrap_control":
                    command = frame["payload"]["command"]
                    if command == "begin_load":
                        generation = frame["payload"]["worker_generation"]
                        data_generation = frame["payload"]["data_generation"]
                        runtime_state = "awaiting_grant"
                    else:
                        assert command == "grant_effects"
                        runtime_state = "ready"
                    sequence += 1
                    payload = {
                        "contract": "managed-sidecar.bootstrap-control.v1",
                        "accepted": True, "command": command,
                        "worker_generation": generation, "runtime_state": runtime_state,
                    }
                else:
                    assert operation in {"frontend.embed_info", "conversation.history_messages"}
                    gate.write(json.dumps({"event": "request", "operation": operation,
                                           "request_id": request_id}) + "\n")
                    gate.flush()
                    reply_line = gate.readline()
                    if not reply_line:
                        return
                    reply = json.loads(reply_line)
                    if reply["outcome"] == "failure":
                        write_frame({"type": "failure", "protocol_version": 3,
                                     "request_id": request_id, "sequence": 0,
                                     "code": "beichen.synthetic_failure", "retryable": False})
                        continue
                    payload = reply.get("payload", info if operation == "frontend.embed_info" else {})
                write_frame({"type": "result", "protocol_version": 3,
                             "request_id": request_id, "sequence": 0, "payload": payload})


if __name__ == "__main__":
    run()
