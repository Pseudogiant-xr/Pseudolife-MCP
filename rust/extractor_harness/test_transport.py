"""Fixture HTTP requests preserve wire bytes without a late body or retry."""
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import run


class Peer:
    def __init__(self, body, *, abort=False):
        self.body = body
        self.abort = abort
        self.writes = []
        self.closed = False

    def sendall(self, data):
        self.writes.append(data)
        # An early-refusal peer may close as soon as it sees headers. Reject
        # a partial request deterministically rather than racing the OS here.
        if self.abort or not data.endswith(b"\r\n\r\n" + self.body):
            raise ConnectionAbortedError("fixture peer closed after headers")

    def setsockopt(self, *args):
        pass

    def makefile(self, *args):
        return io.BytesIO(b"HTTP/1.0 501 fixture\r\nContent-Length: 7\r\n\r\nrefused")

    def close(self):
        self.closed = True


class Transport(unittest.TestCase):
    def test_models_probe_waits_for_a_split_serving_line_on_the_pipe(self):
        with (tempfile.TemporaryDirectory() as tmp,
              patch.object(run.subprocess, "Popen") as spawn,
              patch.object(run.time, "sleep"),
              patch.object(run, "call") as call):
            reader, writer = io.BytesIO(), io.BytesIO()
            with patch.object(reader, "read", side_effect=[
                None, b"codex_shim: serving fixture on http://127.0.0.1:45", b"678/v1\n",
            ]):
                spawn.return_value.poll.side_effect = [None] * 4
                with run.server("native", "codex", Path(tmp) / "case", {},
                                output_pipe=(reader, writer)) as (port, *_):
                    self.assertIs(spawn.call_args.kwargs["stdout"], writer)
                    self.assertEqual(port, 45678)
                call.assert_called_once_with(45678, "GET", "/models")

    def test_models_probe_waits_for_the_native_listeners_port(self):
        for managed in (False, True):
            with self.subTest(managed=managed), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp) / "case"
                with (patch.object(run, "unused_port", side_effect=AssertionError("port reservation raced")),
                      patch.object(run.subprocess, "Popen") as spawn,
                      patch.object(run, "call") as call):
                    def serving(_):
                        # This file is shared with the child while it starts.
                        with (root / "server.log").open("ab") as log:
                            log.write(b"codex_shim: serving fixture on http://127.0.0.1:45678/v1\r\n")

                    spawn.return_value.poll.side_effect = [None, None, None]
                    with patch.object(run.time, "sleep", side_effect=serving):
                        with run.server("native", "codex", root, {}, managed=managed) as (port, *_):
                            self.assertEqual(port, 45678)
                    call.assert_called_once_with(45678, "GET", "/models")

    def test_early_refusal_receives_one_complete_request(self):
        peer = Peer(b"{}")
        with patch("socket.create_connection", return_value=peer) as connect:
            self.assertEqual(run.call(12345, "PUT", "/models", {}), (501, b"refused"))
        connect.assert_called_once()
        self.assertEqual(peer.writes, [
            b"PUT /models HTTP/1.1\r\nHost: 127.0.0.1:12345\r\n"
            b"Accept-Encoding: identity\r\nContent-Length: 2\r\n"
            b"Content-Type: application/json\r\n\r\n{}"
        ])
        self.assertTrue(peer.closed)

    def test_transport_failure_is_not_retried(self):
        peer = Peer(b"{}", abort=True)
        with patch("socket.create_connection", return_value=peer) as connect:
            with self.assertRaises(ConnectionAbortedError):
                run.call(12345, "PUT", "/models", {})
        connect.assert_called_once()
        self.assertEqual(len(peer.writes), 1)
        self.assertTrue(peer.closed)

    def test_absent_empty_and_invalid_bodies_are_preserved(self):
        for method, body in (("GET", None), ("POST", b""), ("POST", b"bad")):
            with self.subTest(method=method, body=body):
                peer = Peer(body or b"")
                with patch("socket.create_connection", return_value=peer):
                    self.assertEqual(run.call(12345, method, "/missing", body), (501, b"refused"))
                self.assertEqual(len(peer.writes), 1)
                headers, sent_body = peer.writes[0].split(b"\r\n\r\n", 1)
                self.assertEqual(sent_body, body or b"")
                if body is None:
                    self.assertNotIn(b"Content-Length", headers)
                else:
                    self.assertIn(f"Content-Length: {len(body)}".encode(), headers)


if __name__ == "__main__":
    unittest.main()
