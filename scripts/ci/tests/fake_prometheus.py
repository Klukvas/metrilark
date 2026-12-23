"""A loopback fake of the Prometheus HTTP API (4-08 S17 tests): /api/v1/query
and /api/v1/query_range answered by a function (query, time) -> samples."""
from __future__ import annotations

import json
import threading
import urllib.parse
from collections.abc import Callable
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

Answer = Callable[[str, float], list[tuple[dict[str, str], float]]]


class FakePrometheus:
    def __init__(self, answer: Answer) -> None:
        self.queries: list[str] = []
        fake = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802 (http.server API)
                url = urllib.parse.urlsplit(self.path)
                params = {k: v[0] for k, v in urllib.parse.parse_qs(url.query).items()}
                fake.queries.append(params["query"])
                if url.path == "/api/v1/query":
                    data = {"resultType": "vector", "result": [
                        {"metric": labels, "value": [float(params["time"]), str(value)]}
                        for labels, value in answer(params["query"], float(params["time"]))]}
                elif url.path == "/api/v1/query_range":
                    data = fake.matrix(answer, params)
                else:
                    self.send_error(404)
                    return
                body = json.dumps({"status": "success", "data": data}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_: object) -> None:
                pass

        self._server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self._server.server_address[1]}"
        self._thread = threading.Thread(target=self._server.serve_forever, args=(0.05,), daemon=True)

    @staticmethod
    def matrix(answer: Answer, params: dict[str, str]) -> dict:
        start, end, step = float(params["start"]), float(params["end"]), float(params["step"])
        series: dict[tuple, list] = {}
        steps = int((end - start) // step)
        for index in range(steps + 1):
            at = start + index * step
            for labels, value in answer(params["query"], at):
                series.setdefault(tuple(sorted(labels.items())), []).append([at, str(value)])
        return {"resultType": "matrix", "result": [{"metric": dict(k), "values": v} for k, v in series.items()]}

    def __enter__(self) -> "FakePrometheus":
        self._thread.start()
        return self

    def __exit__(self, *_: object) -> None:
        self._server.shutdown()
        self._server.server_close()
