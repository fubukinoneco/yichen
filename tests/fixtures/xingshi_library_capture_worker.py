from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from core.beichen_hub.sidecar_protocol import SidecarProtocolServer, SidecarHostGatewayError
from core.beichen_hub.xingshi_graph.sqlite_database import SQLiteDatabase
from core.beichen_hub.xingshi_migration.source import (
    LIBRARY_CAPTURE_OPERATION, LIBRARY_STATUS_OPERATION, LIBRARY_CHECK_OPERATION, NativeLibraryCaptures,
)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--data-root", required=True)
    args, _ = parser.parse_known_args()
    source = SQLiteDatabase(Path(args.data_root) / "synthetic-source.sqlite", schema_name="migration-fixture",
        supported_schema_version=1, busy_timeout_ms=100, schema_sql="""
        CREATE TABLE IF NOT EXISTS schema_meta(key TEXT PRIMARY KEY,value TEXT);
        CREATE TABLE IF NOT EXISTS custom_cognition(id INTEGER PRIMARY KEY,body BLOB);
        """)
    source.start()
    with source.transaction() as connection:
        connection.executemany("INSERT INTO custom_cognition VALUES (?,?)", [(i, b"synthetic" * 1024) for i in range(128)])
    application = SimpleNamespace(xingshi_graph=SimpleNamespace(notebook_v3_repository=SimpleNamespace(database=source)))
    captures = NativeLibraryCaptures()

    def handle(request, responder, cancelled):
        try:
            if request.operation == "system.health":
                responder.complete({"status": "ready", "protocol": "fixture.migration.v1"})
            elif request.operation == LIBRARY_CAPTURE_OPERATION:
                responder.complete(captures.begin(application=application, gateway=server.host_gateway,
                    request_id=request.request_id, payload=request.payload))
            elif request.operation == LIBRARY_STATUS_OPERATION:
                responder.complete(captures.status(request.payload))
            elif request.operation == "fixture.normal_write":
                with source.transaction() as connection:
                    connection.execute("INSERT INTO custom_cognition VALUES ((SELECT max(id)+1 FROM custom_cognition),?)", (b"normal live input",))
                responder.complete({"rows": source.read_one("SELECT count(*) AS count FROM custom_cognition")["count"], "source_running": source.started})
            elif request.operation == "fixture.forged_parent":
                server.host_gateway.request(parent_request_id="unregistered-native-parent", operation=LIBRARY_CHECK_OPERATION,
                    payload=request.payload, timeout_seconds=2.0)
                responder.fail("fixture.forged_parent_was_accepted")
            else:
                responder.fail("fixture.operation_unknown")
        except SidecarHostGatewayError as error:
            responder.fail(error.code)

    server = SidecarProtocolServer(handle)
    try:
        server.serve(sys.stdin.buffer, sys.stdout.buffer, os.environ["YICHEN_MIGRATION_FIXTURE_TOKEN"])
    finally:
        captures.close()
        source.stop()


if __name__ == "__main__":
    main()
