import argparse
import json
import logging
import mimetypes
import os
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from logging.handlers import RotatingFileHandler
from pathlib import Path
from time import time_ns

PORT = 4173
HOSTS = {f"localhost:{PORT}", f"127.0.0.1:{PORT}"}
LOG_PATH = Path("logs/note-editor.log")
log = logging.getLogger("note-editor")


class NoteEditorHandler(SimpleHTTPRequestHandler):
    def log_message(self, format, *args):
        # Request lines can contain OAuth callback parameters.
        pass

    def do_POST(self):
        host = self.headers.get("Host")
        if (
            self.path != "/__onedrive_diagnostics"
            or host not in HOSTS
            or self.headers.get("Origin") != f"http://{host}"
        ):
            self.send_error(404)
            return
        length = self.headers.get("Content-Length", "")
        if not (length.isascii() and length.isdecimal() and len(length) <= 3):
            self.send_error(400)
            return
        try:
            event = json.loads(self.rfile.read(int(length)))
        except (ValueError, RecursionError):
            self.send_error(400)
            return
        if (
            not isinstance(event, dict)
            or event.keys() != {"operation", "status", "content_range_visible"}
            or event["operation"] not in ("graph", "download")
            or type(event["content_range_visible"]) is not bool
        ):
            self.send_error(400)
            return
        status = event["status"]
        if status is not None and not (type(status) is int and 100 <= status <= 599):
            self.send_error(400)
            return
        log.info("%s", json.dumps(event))
        self.send_response(204)
        self.end_headers()


def configure_otlp():
    if not (
        os.getenv("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT")
        or os.getenv("OTEL_EXPORTER_OTLP_ENDPOINT")
    ):
        raise SystemExit("Set OTEL_EXPORTER_OTLP_LOGS_ENDPOINT or OTEL_EXPORTER_OTLP_ENDPOINT.")

    from opentelemetry.exporter.otlp.proto.http.log_exporter import OTLPLogExporter
    from opentelemetry.logs import SeverityNumber
    from opentelemetry.sdk.logs import LoggerProvider
    from opentelemetry.sdk.logs.export import BatchLogRecordProcessor
    from opentelemetry.sdk.resources import Resource

    provider = LoggerProvider(resource=Resource({"service.name": "anymount-note-editor"}))
    provider.add_log_record_processor(BatchLogRecordProcessor(OTLPLogExporter()))
    logger = provider.get_logger("anymount.note_editor.onedrive")

    class OtlpHandler(logging.Handler):
        def emit(self, record):
            logger.emit(
                timestamp=time_ns(),
                severity_number=SeverityNumber.INFO,
                severity_text="INFO",
                body=record.getMessage(),
            )

    log.addHandler(OtlpHandler())
    return provider


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--otlp", action="store_true", help="Export diagnostics over OTLP/HTTP.")
    args = parser.parse_args()
    mimetypes.add_type("text/javascript", ".mjs")
    handler = partial(NoteEditorHandler, directory=Path(__file__).parent)
    with ThreadingHTTPServer(("127.0.0.1", PORT), handler) as server:
        if args.otlp:
            configure_otlp()
        LOG_PATH.parent.mkdir(exist_ok=True)
        sink = RotatingFileHandler(LOG_PATH, maxBytes=1_000_000, backupCount=1, encoding="utf-8")
        sink.setFormatter(logging.Formatter("%(asctime)s %(message)s"))
        log.addHandler(sink)
        log.setLevel(logging.INFO)
        destination = f"{LOG_PATH} + OTLP" if args.otlp else LOG_PATH
        print(f"Serving http://localhost:{PORT}; diagnostics: {destination}", flush=True)
        server.serve_forever()
