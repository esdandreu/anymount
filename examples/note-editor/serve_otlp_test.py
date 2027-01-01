import json
import logging
import os
import unittest
from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from queue import Queue
from threading import Thread
from unittest.mock import patch

from opentelemetry.proto.collector.logs.v1.logs_service_pb2 import ExportLogsServiceRequest

from serve import NoteEditorHandler, configure_otlp, log


@contextmanager
def running_server(handler):
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        worker = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.01})
        worker.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            worker.join()


class OtlpTest(unittest.TestCase):
    def test_requires_an_explicit_destination(self):
        with patch.dict(os.environ, clear=True):
            with self.assertRaisesRegex(SystemExit, "OTEL_EXPORTER_OTLP"):
                configure_otlp()

    def test_exports_to_grafana_compatible_base_endpoint(self):
        self.assert_diagnostic_export(
            {
                "OTEL_EXPORTER_OTLP_ENDPOINT": "/otlp",
                "OTEL_EXPORTER_OTLP_HEADERS": "authorization=Basic%20test-ingest-token",
            },
            "/otlp/v1/logs",
            "Basic test-ingest-token",
        )

    def test_logs_endpoint_and_headers_override_shared_settings(self):
        self.assert_diagnostic_export(
            {
                "OTEL_EXPORTER_OTLP_ENDPOINT": "/unused",
                "OTEL_EXPORTER_OTLP_HEADERS": "authorization=Basic%20unused",
                "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT": "/collector/v1/logs",
                "OTEL_EXPORTER_OTLP_LOGS_HEADERS": "authorization=Bearer%20test-ingest-token",
            },
            "/collector/v1/logs",
            "Bearer test-ingest-token",
        )

    def assert_diagnostic_export(self, settings, expected_path, expected_authorization):
        received = Queue()

        class Receiver(BaseHTTPRequestHandler):
            def do_POST(self):
                request = ExportLogsServiceRequest.FromString(
                    self.rfile.read(int(self.headers["Content-Length"]))
                )
                received.put(
                    (self.path, self.headers["Content-Type"], self.headers["Authorization"], request)
                )
                self.send_response(200)
                self.end_headers()

        event = {"operation": "download", "status": 206, "content_range_visible": False}
        with running_server(Receiver) as receiver:
            origin = f"http://127.0.0.1:{receiver}"
            env = {
                name: origin + value if name.endswith("_ENDPOINT") else value
                for name, value in settings.items()
            }
            with patch.dict(os.environ, env, clear=True):
                provider = configure_otlp()
                level = log.level
                log.setLevel(logging.INFO)
                try:
                    with running_server(NoteEditorHandler) as editor:
                        conn = HTTPConnection("127.0.0.1", editor, timeout=3)
                        self.addCleanup(conn.close)
                        headers = {"Host": "localhost:4173", "Origin": "http://localhost:4173"}
                        for body, expected in [(dict(event, url="private-url"), 400), (event, 204)]:
                            conn.request("POST", "/__onedrive_diagnostics", json.dumps(body), headers)
                            response = conn.getresponse()
                            self.assertEqual(response.status, expected)
                            self.assertNotIn(b"test-ingest-token", response.read())
                    self.assertTrue(provider.force_flush(timeout_millis=3000))
                    path, content_type, authorization, payload = received.get(timeout=3)
                finally:
                    provider.shutdown()
                    log.removeHandler(log.handlers[-1])
                    log.setLevel(level)

        self.assertEqual(path, expected_path)
        self.assertEqual(content_type, "application/x-protobuf")
        self.assertEqual(authorization, expected_authorization)
        self.assertTrue(received.empty())
        resource, = payload.resource_logs
        self.assertEqual(
            {item.key: item.value.string_value for item in resource.resource.attributes},
            {"service.name": "anymount-note-editor"},
        )
        scope, = resource.scope_logs
        record, = scope.log_records
        self.assertEqual(json.loads(record.body.string_value), event)


if __name__ == "__main__":
    unittest.main()
