#!/usr/bin/env python3
"""Check fixed public read-only feed endpoints from a paper host."""
from __future__ import annotations

import base64
import hashlib
import json
import secrets
from datetime import datetime, timezone
import socket
import ssl
import time
import urllib.error
import urllib.request

TIMEOUT_SECONDS = 6
MAX_RESPONSE_BYTES = 512 * 1024
GAMMA_URL = "https://gamma-api.polymarket.com/markets?active=true&closed=false&limit=3"
CLOB_BOOK_URL = "https://clob.polymarket.com/book?token_id={}"
CLOB_TIME_URL = "https://clob.polymarket.com/time"
WS_HOST = "ws-subscriptions-clob.polymarket.com"
WS_PATH = "/ws/market"
ESPN_SCOREBOARD_URL = "https://site.api.espn.com/apis/site/v2/sports/football/nfl/scoreboard"
NCAA_SOCCER_URL = "https://www.ncaa.com/scoreboard/soccer-men/d1/"
NCAA_MARKER = '<script type="application/json" data-drupal-selector="drupal-settings-json">'
KALSHI_URL = "https://api.elections.kalshi.com/trade-api/v2/markets?limit=1"


def _error_kind(exc: BaseException) -> str:
    if isinstance(exc, (TimeoutError, socket.timeout)):
        return "timeout"
    if isinstance(exc, ssl.SSLError):
        return "tls"
    if isinstance(exc, socket.gaierror):
        return "dns"
    if isinstance(exc, urllib.error.HTTPError):
        return "http"
    if isinstance(exc, (ConnectionError, OSError)):
        return "network"
    return "unavailable"


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, _req, _fp, _code, _msg, _headers, _newurl):
        return None


def _open_public(url: str, timeout: float = TIMEOUT_SECONDS) -> tuple[int, bytes]:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), _NoRedirect())
    opener.addheaders = []
    request = urllib.request.Request(url, headers={"Accept": "*/*"})
    with opener.open(request, timeout=timeout) as response:
        body = response.read(MAX_RESPONSE_BYTES)
        return int(response.status), body


def espn_scoreboard_url(date: str | None = None) -> str:
    # Mirror the paper client's NFL path, request date, and non-college limit.
    request_date = date or datetime.now(timezone.utc).strftime("%Y%m%d")
    return f"{ESPN_SCOREBOARD_URL}?dates={request_date}&limit=100"


def check_https(name: str, url: str, valid_json_shape) -> dict[str, object]:
    started = time.monotonic()
    # Explicitly bypass environment proxy configuration; the target is fixed above.
    try:
        status, body = _open_public(url, timeout=5 if name == "espn" else TIMEOUT_SECONDS)
        try:
            payload = json.loads(body)
            schema_ok = valid_json_shape(payload)
        except (ValueError, TypeError):
            schema_ok = False
        ok = 200 <= status < 300 and schema_ok
        result = {"service": name, "protocol": "https", "ok": ok, "status": status,
                  "latency_ms": round((time.monotonic() - started) * 1000)}
        if not schema_ok:
            result["error"] = "schema"
        return result
    except Exception as exc:
        status = int(exc.code) if isinstance(exc, urllib.error.HTTPError) else None
        return {"service": name, "protocol": "https", "ok": False, "status": status,
                "latency_ms": round((time.monotonic() - started) * 1000), "error": _error_kind(exc)}


def check_ncaa_soccer(date: str) -> dict[str, object]:
    started = time.monotonic()
    result: dict[str, object] = {"service": "ncaa_soccer", "protocol": "https", "ok": False}
    url = NCAA_SOCCER_URL + date
    try:
        status, body = _open_public(url, timeout=8)
        result["status"] = status
        page = body.decode("utf-8")
        data = page.split(NCAA_MARKER, 1)[1].split("</script>", 1)[0] if NCAA_MARKER in page else ""
        root = json.loads(data) if data else None
        scoreboard = root.get("scoreboard") if isinstance(root, dict) else None
        parts = date.split("/")
        expected_date = {"year": parts[0], "month": parts[1], "day": parts[2]}
        shape_ok = (isinstance(scoreboard, dict)
                    and scoreboard.get("currentDate") == expected_date
                    and scoreboard.get("sportCode") == "MSO"
                    and isinstance(scoreboard.get("initialGames"), list))
        result["ok"] = 200 <= status < 300 and shape_ok
        if not shape_ok:
            result["error"] = "schema"
    except Exception as exc:
        result["status"] = int(exc.code) if isinstance(exc, urllib.error.HTTPError) else None
        result["error"] = _error_kind(exc) if not isinstance(exc, (ValueError, UnicodeError)) else "schema"
    result["latency_ms"] = round((time.monotonic() - started) * 1000)
    return result


def check_polymarket_rest() -> list[dict[str, object]]:
    gamma_started = time.monotonic()
    gamma: dict[str, object] = {"service": "polymarket_gamma", "protocol": "https", "ok": False}
    clob: dict[str, object] = {"service": "polymarket_clob", "protocol": "https", "ok": False}
    token_id = None
    try:
        status, body = _open_public(GAMMA_URL)
        gamma["status"] = status
        payload = json.loads(body)
        if (not 200 <= status < 300 or not isinstance(payload, list)
                or not all(isinstance(market, dict) for market in payload)):
            gamma["error"] = "schema"
        else:
            gamma["ok"] = True
            for market in payload:
                if not isinstance(market, dict) or market.get("active") is not True or market.get("closed") is True:
                    continue
                if "clobTokenIds" not in market:
                    continue
                token_ids = market["clobTokenIds"]
                if isinstance(token_ids, str):
                    try:
                        token_ids = json.loads(token_ids)
                    except ValueError:
                        gamma["ok"] = False
                        gamma["error"] = "schema"
                        break
                if not isinstance(token_ids, list):
                    gamma["ok"] = False
                    gamma["error"] = "schema"
                    break
                if not token_ids:
                    continue
                candidate = token_ids[0]
                if not isinstance(candidate, str) or not candidate.isascii() or not candidate.isdigit():
                    gamma["ok"] = False
                    gamma["error"] = "schema"
                    break
                token_id = candidate
                break
    except json.JSONDecodeError:
        gamma["ok"] = False
        gamma["error"] = "schema"
    except Exception as exc:
        gamma["status"] = int(exc.code) if isinstance(exc, urllib.error.HTTPError) else gamma.get("status")
        gamma["ok"] = False
        gamma["error"] = _error_kind(exc)
    gamma["latency_ms"] = round((time.monotonic() - gamma_started) * 1000)

    clob_started = time.monotonic()
    try:
        if token_id is not None:
            status, body = _open_public(CLOB_BOOK_URL.format(token_id))
            book = json.loads(body)
            schema_ok = isinstance(book, dict) and isinstance(book.get("bids"), list) and isinstance(book.get("asks"), list)
            clob["sampled"] = True
            clob["status"] = status
            clob["ok"] = 200 <= status < 300 and schema_ok
            if not schema_ok:
                clob["error"] = "schema"
        else:
            # Keep host reachability distinct from the unavailable sample book.
            status, body = _open_public(CLOB_TIME_URL)
            json.loads(body)
            clob.update({"sampled": False, "path": "time", "status": status,
                         "ok": 200 <= status < 300})
    except Exception as exc:
        clob["status"] = int(exc.code) if isinstance(exc, urllib.error.HTTPError) else None
        clob["error"] = _error_kind(exc)
    clob["latency_ms"] = round((time.monotonic() - clob_started) * 1000)
    return [gamma, clob]


def _recv_exact(sock, size: int) -> bytes:
    data = bytearray()
    while len(data) < size:
        chunk = sock.recv(size - len(data))
        if not chunk:
            break
        data.extend(chunk)
    return bytes(data)


def _read_headers(sock: ssl.SSLSocket) -> bytes:
    data = bytearray()
    while b"\r\n\r\n" not in data and len(data) < 16_384:
        byte = sock.recv(1)
        if not byte:
            break
        data.extend(byte)
    return bytes(data)


def check_polymarket_ws() -> dict[str, object]:
    started = time.monotonic()
    result: dict[str, object] = {"service": "polymarket_market_ws", "protocol": "wss", "ok": False}
    sock: ssl.SSLSocket | None = None
    try:
        raw = socket.create_connection((WS_HOST, 443), timeout=TIMEOUT_SECONDS)
        context = ssl.create_default_context()
        sock = context.wrap_socket(raw, server_hostname=WS_HOST)
        sock.settimeout(TIMEOUT_SECONDS)
        key = base64.b64encode(secrets.token_bytes(16)).decode("ascii")
        request = (f"GET {WS_PATH} HTTP/1.1\r\nHost: {WS_HOST}\r\nUpgrade: websocket\r\n"
                   f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n")
        sock.sendall(request.encode("ascii"))
        headers = _read_headers(sock).decode("iso-8859-1", "replace")
        lines = headers.split("\r\n")
        status = int(lines[0].split(" ", 2)[1]) if lines and len(lines[0].split()) >= 2 else None
        header_map = {}
        for line in lines[1:]:
            if ":" in line:
                key_name, value = line.split(":", 1)
                header_map[key_name.strip().lower()] = value.strip()
        expected = base64.b64encode(hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()
        valid = (status == 101 and header_map.get("sec-websocket-accept") == expected
                 and "websocket" in header_map.get("upgrade", "").lower()
                 and "upgrade" in {token.strip().lower() for token in header_map.get("connection", "").split(",")})
        result["status"] = status
        if not valid:
            result["error"] = "handshake"
        else:
            # RFC 6455 control ping; masked client payload is required.
            mask = secrets.token_bytes(4)
            payload = b"egress"
            masked = bytes(ch ^ mask[i % 4] for i, ch in enumerate(payload))
            sock.sendall(bytes((0x89, 0x80 | len(payload))) + mask + masked)
            frame = _recv_exact(sock, 2)
            if len(frame) == 2:
                final = bool(frame[0] & 0x80)
                reserved_clear = frame[0] & 0x70 == 0
                is_pong = frame[0] & 0x0F == 0x0A
                masked = bool(frame[1] & 0x80)
                length = frame[1] & 0x7F
                pong = _recv_exact(sock, length) if length <= 125 else b""
                result["ok"] = final and reserved_clear and is_pong and not masked and length == len(payload) and pong == payload
            if not result["ok"]:
                result["error"] = "ping"
    except Exception as exc:
        result["error"] = _error_kind(exc)
    finally:
        if sock is not None:
            try:
                sock.close()
            except OSError:
                pass
    result["latency_ms"] = round((time.monotonic() - started) * 1000)
    return result


def main() -> int:
    kalshi_schema = lambda payload: isinstance(payload, dict) and isinstance(payload.get("markets"), list)
    espn_schema = lambda payload: isinstance(payload, dict) and isinstance(payload.get("events"), list)
    request_date = datetime.now(timezone.utc).strftime("%Y%m%d")
    results = [
        check_https("kalshi", KALSHI_URL, kalshi_schema),
        check_https("espn", espn_scoreboard_url(request_date), espn_schema),
        check_ncaa_soccer(f"{request_date[:4]}/{request_date[4:6]}/{request_date[6:]}")
    ]
    results.extend(check_polymarket_rest())
    results.append(check_polymarket_ws())
    print(json.dumps({"check": "paper_egress", "results": results}, separators=(",", ":")))
    return 0 if all(row["ok"] for row in results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
