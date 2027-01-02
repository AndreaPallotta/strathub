import importlib.util
import io
import pathlib
import unittest
from urllib.parse import parse_qs, urlsplit
from unittest.mock import patch

SCRIPT = pathlib.Path(__file__).resolve().parents[1] / "check-paper-egress.py"
spec = importlib.util.spec_from_file_location("paper_egress", SCRIPT)
probe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe)


class Response:
    def __init__(self, status=200, body=b"ok"):
        self.status = status
        self.body = body

    def __enter__(self):
        return self

    def __exit__(self, *_args):
        return False

    def read(self, _size=-1):
        return self.body


class FakeSocket:
    def __init__(self, handshake):
        self.data = io.BytesIO(handshake + b"\x8a\x06egress")
        self.sent = []
        self.timeout = None
        self.closed = False

    def settimeout(self, value):
        self.timeout = value

    def sendall(self, data):
        self.sent.append(data)

    def recv(self, size):
        return self.data.read(size)

    def close(self):
        self.closed = True


class FakeContext:
    def __init__(self, socket):
        self.socket = socket

    def wrap_socket(self, _raw, server_hostname):
        self.server_hostname = server_hostname
        return self.socket


class PaperEgressTests(unittest.TestCase):
    def test_espn_probe_matches_paper_client_url_parameters(self):
        url = probe.espn_scoreboard_url("20270102")
        parsed = urlsplit(url)
        self.assertEqual(parsed.netloc, "site.api.espn.com")
        self.assertEqual(parsed.path, "/apis/site/v2/sports/football/nfl/scoreboard")
        self.assertEqual(parse_qs(parsed.query), {"dates": ["20270102"], "limit": ["100"]})

    def test_http_request_uses_reqwest_default_headers_without_credentials(self):
        class Opener:
            def open(self, request, timeout):
                self.request = request
                self.timeout = timeout
                return Response(200, b"{}")

        opener = Opener()
        with patch.object(probe.urllib.request, "build_opener", return_value=opener):
            probe._open_public(probe.espn_scoreboard_url("20270102"), timeout=5)
        self.assertIsNone(opener.request.get_header("User-agent"))
        self.assertEqual(opener.request.get_header("Accept"), "*/*")
        self.assertEqual(opener.timeout, 5)
        self.assertNotIn("Authorization", opener.request.headers)
        self.assertEqual(opener.addheaders, [])

    def test_ncaa_probe_matches_dated_parser_marker_and_schema(self):
        date = "2027/01/02"
        scoreboard = {"currentDate": {"year": "2027", "month": "01", "day": "02"},
                      "sportCode": "MSO", "initialGames": []}
        body = (probe.NCAA_MARKER + __import__("json").dumps({"scoreboard": scoreboard}) + "</script>").encode()
        with patch.object(probe, "_open_public", return_value=(200, body)) as opened:
            result = probe.check_ncaa_soccer(date)
        self.assertTrue(result["ok"])
        self.assertEqual(opened.call_args.args[0], probe.NCAA_SOCCER_URL + date)
        self.assertEqual(opened.call_args.kwargs["timeout"], 8)

    def test_ncaa_probe_rejects_wrong_parser_date(self):
        body = (probe.NCAA_MARKER + '{"scoreboard":{"currentDate":{"year":"2027","month":"01","day":"01"},"sportCode":"MSO","initialGames":[]}}</script>').encode()
        with patch.object(probe, "_open_public", return_value=(200, body)):
            result = probe.check_ncaa_soccer("2027/01/02")
        self.assertFalse(result["ok"])
        self.assertEqual(result["error"], "schema")

    def test_https_success_reports_only_status_metadata(self):
        with patch.object(probe, "_open_public", return_value=(204, b'{"markets":[]}')):
            result = probe.check_https("kalshi", "fixed", lambda payload: isinstance(payload, dict) and isinstance(payload.get("markets"), list))
        self.assertTrue(result["ok"])
        self.assertEqual(result["status"], 204)
        self.assertNotIn("private payload", repr(result))

    def test_https_rejects_success_status_with_wrong_payload_schema(self):
        with patch.object(probe, "_open_public", return_value=(200, b"<html>ok</html>")):
            result = probe.check_https("espn", "fixed", lambda payload: isinstance(payload, dict) and isinstance(payload.get("events"), list))
        self.assertFalse(result["ok"])
        self.assertEqual(result["error"], "schema")

    def test_https_403_preserves_status_without_response_body(self):
        error = probe.urllib.error.HTTPError("https://site.api.espn.com", 403, "forbidden", {}, None)
        try:
            with patch.object(probe, "_open_public", side_effect=error):
                result = probe.check_https("espn", probe.espn_scoreboard_url("20270102"), lambda payload: True)
        finally:
            error.close()
        self.assertFalse(result["ok"])
        self.assertEqual(result["status"], 403)
        self.assertEqual(result["error"], "http")
        self.assertNotIn("private", repr(result))

    def test_https_failure_is_redacted(self):
        with patch.object(probe, "_open_public", side_effect=TimeoutError("private detail")):
            result = probe.check_https("espn", "fixed", lambda payload: isinstance(payload, dict) and isinstance(payload.get("events"), list))
        self.assertFalse(result["ok"])
        self.assertEqual(result["error"], "timeout")
        self.assertNotIn("private detail", repr(result))

    def test_polymarket_rest_uses_dynamic_public_token_and_discards_payload(self):
        gamma = b'[{"active":true,"closed":false,"clobTokenIds":["123456789"]}]'
        book = b'{"bids":[],"asks":[],"secret":"discard"}'
        with patch.object(probe, "_open_public", side_effect=[(200, gamma), (200, book)]) as opened:
            gamma_result, clob_result = probe.check_polymarket_rest()
        self.assertTrue(gamma_result["ok"])
        self.assertTrue(clob_result["ok"])
        self.assertTrue(clob_result["sampled"])
        self.assertEqual(opened.call_args_list[1].args[0], probe.CLOB_BOOK_URL.format("123456789"))
        self.assertNotIn("secret", repr((gamma_result, clob_result)))

    def test_polymarket_rest_falls_back_to_time_without_book_sample(self):
        gamma = b'[{"active":true,"closed":true,"clobTokenIds":["123456789"]}]'
        with patch.object(probe, "_open_public", side_effect=[(200, gamma), (200, b"1")]) as opened:
            _gamma_result, clob_result = probe.check_polymarket_rest()
        self.assertTrue(clob_result["ok"])
        self.assertFalse(clob_result["sampled"])
        self.assertEqual(clob_result["path"], "time")
        self.assertEqual(opened.call_args_list[1].args[0], probe.CLOB_TIME_URL)

    def test_gamma_malformed_token_invalidates_check_and_does_not_fall_through(self):
        gamma = b'[{"active":true,"closed":false,"clobTokenIds":"not-json"},{"active":true,"closed":false,"clobTokenIds":["123456789"]}]'
        with patch.object(probe, "_open_public", side_effect=[(200, gamma), (200, b"1")]) as opened:
            gamma_result, clob_result = probe.check_polymarket_rest()
        self.assertFalse(gamma_result["ok"])
        self.assertEqual(gamma_result["error"], "schema")
        self.assertFalse(clob_result["sampled"])
        self.assertEqual(opened.call_args_list[1].args[0], probe.CLOB_TIME_URL)

    def test_gamma_invalid_json_does_not_report_success(self):
        with patch.object(probe, "_open_public", side_effect=[(200, b"{"), (200, b"1")]):
            gamma_result, _ = probe.check_polymarket_rest()
        self.assertFalse(gamma_result["ok"])
        self.assertEqual(gamma_result["error"], "schema")

    def test_websocket_rejects_masked_or_non_final_pong(self):
        import base64
        import hashlib
        raw_key = b"z" * 16
        key = base64.b64encode(raw_key).decode()
        accept = base64.b64encode(hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()
        handshake = ("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " + accept + "\r\n\r\n").encode()
        for frame in (b"\x0a\x06egress", b"\x8a\x86egress"):
            socket = FakeSocket.__new__(FakeSocket)
            socket.data = io.BytesIO(handshake + frame)
            socket.sent = []
            socket.closed = False
            socket.settimeout = lambda _value: None
            socket.sendall = socket.sent.append
            socket.recv = socket.data.read
            socket.close = lambda: setattr(socket, "closed", True)
            with self.subTest(frame=frame), patch.object(probe.socket, "create_connection", return_value=object()), patch.object(probe.ssl, "create_default_context", return_value=FakeContext(socket)), patch.object(probe.secrets, "token_bytes", side_effect=[raw_key, b"m" * 4]):
                result = probe.check_polymarket_ws()
            self.assertFalse(result["ok"])
            self.assertEqual(result["error"], "ping")

    def test_websocket_requires_valid_upgrade_and_pong(self):
        import base64
        import hashlib
        raw_key = b"k" * 16
        key = base64.b64encode(raw_key).decode()
        accept = base64.b64encode(hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()
        socket = FakeSocket(("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: keep-alive, Upgrade\r\nSec-WebSocket-Accept: " + accept + "\r\n\r\n").encode())
        context = FakeContext(socket)
        with patch.object(probe.socket, "create_connection", return_value=object()), patch.object(probe.ssl, "create_default_context", return_value=context), patch.object(probe.secrets, "token_bytes", side_effect=[raw_key, b"m" * 4]):
            result = probe.check_polymarket_ws()
        self.assertTrue(result["ok"])
        self.assertEqual(result["status"], 101)
        self.assertEqual(socket.sent[0].split(b"\r\n", 1)[0], b"GET /ws/market HTTP/1.1")
        self.assertTrue(socket.sent[1][0] & 0x0F == 0x09)
        self.assertEqual(len(socket.sent[1][2:6]), 4)
        self.assertTrue(socket.closed)

    def test_header_reader_stops_at_boundary(self):
        class Reader:
            def __init__(self):
                self.buf = io.BytesIO(b"HTTP/1.1 101 OK\r\n\r\nleftover")

            def recv(self, _size):
                return self.buf.read(1)

        self.assertEqual(probe._read_headers(Reader()), b"HTTP/1.1 101 OK\r\n\r\n")


if __name__ == "__main__":
    unittest.main()
