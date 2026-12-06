"""Controlled stdio peer for desktop admission and cache tests."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import sys
import threading


TOKEN = "a" * 64


class Liveness(BaseHTTPRequestHandler):
    def do_GET(self):
        valid = (
            self.path == "/api/frontend/liveness"
            and self.headers.get("X-Yichen-Embed-Token") == TOKEN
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
    with ThreadingHTTPServer(("127.0.0.1", 0), Liveness) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        info = {
            "url": f"http://127.0.0.1:{server.server_port}/settings#access_token={TOKEN}",
            "assistant_name": "synthetic-cold-frontend",
        }
        with socket.create_connection(("127.0.0.1", config["control_port"]), timeout=5) as control:
            control.settimeout(None)
            with control.makefile("rw", encoding="utf-8", newline="\n") as gate:
                exchange(gate, info)


def exchange(gate, info):
    runtime_state = "awaiting_data"
    generation = None
    data_generation = None
    sequence = 0
    deferred = []
    gate.write(json.dumps({"event": "ready", "info": info}) + "\n")
    gate.flush()
    for line in sys.stdin:
        frame = json.loads(line)
        if frame["type"] == "shutdown":
            return
        if frame["type"] == "hello":
            assert frame["session_token"] == os.environ["YICHEN_SIDECAR_SESSION_TOKEN"]
            write_frame({
                "type": "hello_accepted", "protocol_version": 3,
                "max_frame_bytes": 4194304, "max_request_bytes": 2097152,
                "max_result_bytes": 4194304, "max_in_flight": 4,
            })
            continue
        assert frame["type"] == "request"
        operation = frame["operation"]
        result = {
            "type": "result", "protocol_version": 3,
            "request_id": frame["request_id"], "sequence": 0,
        }
        if operation == "system.health":
            result["payload"] = {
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
            result["payload"] = {
                "contract": "managed-sidecar.bootstrap-control.v1",
                "accepted": True, "command": command,
                "worker_generation": generation, "runtime_state": runtime_state,
            }
        else:
            assert operation in {
                "frontend.embed_info", "conversation.history_messages", "settings.sequence.monitoring.read",
            }
            expected = {"synthetic": True} if operation == "settings.sequence.monitoring.read" else {}
            assert frame["payload"] == expected
            gate.write(json.dumps({"event": "request", "operation": operation}) + "\n")
            gate.flush()
            reply_line = gate.readline()
            if not reply_line:
                return
            reply = json.loads(reply_line)
            if reply.get("flush_deferred"):
                for pending in deferred:
                    write_frame(pending)
                deferred.clear()
            if reply["outcome"] == "failure":
                result.update(type="failure", code="beichen.synthetic_failure", retryable=False)
            else:
                result["payload"] = reply.get(
                    "payload", info if operation == "frontend.embed_info" else {}
                )
                if reply["outcome"] == "defer":
                    deferred.append(result)
                    continue
                assert reply["outcome"] == "result"
        write_frame(result)


if __name__ == "__main__":
    run()
