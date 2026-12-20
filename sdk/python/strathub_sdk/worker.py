"""Stdio JSON-RPC 2.0 strategy worker runtime for StratHub v3."""

from __future__ import annotations

from abc import ABC, abstractmethod
import json
import sys
from typing import Any, TextIO

from strathub_sdk.models import OrderBookSnapshot, OrderIntent, StrategyContext


class Strategy(ABC):
    """Base interface implemented by out-of-process Python strategies."""

    def __init__(self, strategy_id: str, name: str, params: dict[str, float] | None = None) -> None:
        self.strategy_id = strategy_id
        self.name = name
        self.params: dict[str, float] = dict(params or {})

    def get_param(self, key: str, default: float) -> float:
        return float(self.params.get(key, default))

    def update_params(self, params: dict[str, float]) -> None:
        self.params = {str(k): float(v) for k, v in params.items()}

    def on_start(self) -> None:
        return None

    @abstractmethod
    def on_tick(self, ctx: StrategyContext, book: OrderBookSnapshot) -> list[OrderIntent]:
        raise NotImplementedError

    def on_fill(self, fill: dict[str, Any]) -> None:
        del fill

    def on_settle(self, record: dict[str, Any]) -> None:
        del record


def _ok(req_id: Any, result: Any) -> dict[str, Any]:
    return {"jsonrpc": "2.0", "id": req_id, "result": result}


def _err(req_id: Any, code: int, message: str) -> dict[str, Any]:
    return {"jsonrpc": "2.0", "id": req_id, "error": {"code": code, "message": message}}


class JsonRpcWorker:
    """Line-delimited JSON-RPC 2.0 dispatcher with explicit error reporting."""

    def __init__(self, strategy: Strategy, stderr: TextIO | None = None) -> None:
        self.strategy = strategy
        self._stderr = stderr if stderr is not None else sys.stderr

    def handle_request(self, raw_line: str) -> tuple[dict[str, Any], bool]:
        try:
            payload = json.loads(raw_line)
        except json.JSONDecodeError as exc:
            return _err(None, -32700, f"parse error: {exc}"), False

        if not isinstance(payload, dict):
            return _err(None, -32600, "invalid request: expected JSON object"), False

        req_id = payload.get("id")
        method = payload.get("method")
        params = payload.get("params") or {}

        try:
            if method == "initialize":
                return (
                    _ok(
                        req_id,
                        {
                            "strategy_id": self.strategy.strategy_id,
                            "name": self.strategy.name,
                            "params": self.strategy.params,
                        },
                    ),
                    False,
                )
            if method == "on_start":
                self.strategy.on_start()
                return _ok(req_id, {"ok": True}), False
            if method == "update_params":
                if not isinstance(params, dict):
                    return _err(req_id, -32602, "update_params expects an object"), False
                raw_map = params.get("params", params)
                self.strategy.update_params(raw_map)
                return _ok(req_id, {"params": self.strategy.params}), False
            if method == "on_tick":
                ctx = StrategyContext.from_dict(params["ctx"])
                book = OrderBookSnapshot.from_dict(params["book"])
                intents = self.strategy.on_tick(ctx, book)
                return _ok(req_id, {"intents": [i.to_dict() for i in intents]}), False
            if method == "on_fill":
                self.strategy.on_fill(params.get("fill", params))
                return _ok(req_id, {"ok": True}), False
            if method == "on_settle":
                self.strategy.on_settle(params.get("record", params))
                return _ok(req_id, {"ok": True}), False
            if method == "shutdown":
                return _ok(req_id, {"ok": True}), True
            return _err(req_id, -32601, f"method not found: {method!r}"), False
        except Exception as exc:  # noqa: BLE001
            self._stderr.write(f"[strathub_sdk] error in {method}: {exc}\n")
            self._stderr.flush()
            return _err(req_id, -32000, str(exc)), False

    def serve(self, stdin: TextIO | None = None, stdout: TextIO | None = None) -> None:
        in_stream = stdin if stdin is not None else sys.stdin
        out_stream = stdout if stdout is not None else sys.stdout
        for line in in_stream:
            stripped = line.strip()
            if not stripped:
                continue
            response, should_exit = self.handle_request(stripped)
            out_stream.write(json.dumps(response, separators=(",", ":")) + "\n")
            out_stream.flush()
            if should_exit:
                break


def run_stdio_worker(strategy: Strategy) -> None:
    """Starts the blocking stdio JSON-RPC worker loop for `strategy`."""
    JsonRpcWorker(strategy).serve()
