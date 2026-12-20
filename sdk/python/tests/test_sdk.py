"""Unit tests for strathub_sdk (runnable via `python3 -m unittest` or `pytest`)."""

from __future__ import annotations

import io
import json
import unittest

from strathub_sdk import (
    JsonRpcWorker,
    OrderBookSnapshot,
    OrderIntent,
    OrderSide,
    Outcome,
    PriceLevel,
    Strategy,
    StrategyContext,
    Venue,
)
from strathub_sdk.examples.binary_arb import ReferenceBinaryArbStrategy


class ExplodingStrategy(Strategy):
    def __init__(self) -> None:
        super().__init__("boom", "Exploding Strategy")

    def on_tick(self, ctx: StrategyContext, book: OrderBookSnapshot) -> list[OrderIntent]:
        del ctx, book
        raise RuntimeError("strategy exploded")


class TestStrathubSdk(unittest.TestCase):
    def test_models_validation_and_complement_parity(self) -> None:
        with self.assertRaises(ValueError):
            PriceLevel(1.5, 10.0)
        with self.assertRaises(ValueError):
            PriceLevel(0.5, 0.0)
        with self.assertRaises(ValueError):
            OrderIntent("s", Venue.KALSHI, "KX", Outcome.YES, OrderSide.BUY, -1.0)

        yes = OrderBookSnapshot.from_dict(
            {
                "venue": "kalshi",
                "market_id": "KX1",
                "outcome": "yes",
                "timestamp_ms": 1000,
                "bids": [{"price": 0.40, "size": 5.0}, {"price": 0.45, "size": 8.0}],
                "asks": [{"price": 0.55, "size": 6.0}, {"price": 0.50, "size": 4.0}],
            }
        )
        self.assertAlmostEqual(yes.best_bid.price, 0.45)  # type: ignore[union-attr]
        self.assertAlmostEqual(yes.best_ask.price, 0.50)  # type: ignore[union-attr]
        self.assertAlmostEqual(yes.mid_price, 0.475)  # type: ignore[arg-type]
        self.assertAlmostEqual(yes.spread, 0.05)  # type: ignore[arg-type]

        no = yes.complement_book()
        self.assertEqual(no.outcome, Outcome.NO)
        self.assertAlmostEqual(no.best_bid.price, 0.50)  # type: ignore[union-attr]
        self.assertAlmostEqual(no.best_ask.price, 0.55)  # type: ignore[union-attr]

    def test_reference_strategy_emits_typed_buy_sell_and_respects_kill_switch(self) -> None:
        strat = ReferenceBinaryArbStrategy(
            {"entry_max_ask": 0.48, "exit_min_bid": 0.62, "order_size": 10.0, "max_position": 20.0}
        )
        low_book = OrderBookSnapshot.from_dict(
            {
                "venue": "kalshi",
                "market_id": "KXFED",
                "outcome": "yes",
                "timestamp_ms": 1,
                "bids": [{"price": 0.42, "size": 50.0}],
                "asks": [{"price": 0.45, "size": 50.0}],
            }
        )
        flat_ctx = StrategyContext(now_ms=1, kill_switch_triggered=False, positions={})
        buys = strat.on_tick(flat_ctx, low_book)
        self.assertEqual(len(buys), 1)
        self.assertEqual(buys[0].side, OrderSide.BUY)
        self.assertEqual(buys[0].outcome, Outcome.YES)
        self.assertEqual(buys[0].to_dict()["side"], "buy")

        # Kill switch blocks BUY entries.
        kill_ctx = StrategyContext(now_ms=2, kill_switch_triggered=True, positions={})
        self.assertEqual(strat.on_tick(kill_ctx, low_book), [])

        # Kill switch still allows SELL exits.
        high_book = OrderBookSnapshot.from_dict(
            {
                "venue": "kalshi",
                "market_id": "KXFED",
                "outcome": "yes",
                "timestamp_ms": 3,
                "bids": [{"price": 0.65, "size": 50.0}],
                "asks": [{"price": 0.68, "size": 50.0}],
            }
        )
        held_kill_ctx = StrategyContext(
            now_ms=3,
            kill_switch_triggered=True,
            positions={"kalshi:KXFED:yes": 10.0},
        )
        sells = strat.on_tick(held_kill_ctx, high_book)
        self.assertEqual(len(sells), 1)
        self.assertEqual(sells[0].side, OrderSide.SELL)
        self.assertEqual(sells[0].to_dict()["side"], "sell")

    def test_json_rpc_worker_lifecycle_and_explicit_errors(self) -> None:
        requests = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
            {"jsonrpc": "2.0", "id": 2, "method": "on_start", "params": {}},
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "update_params",
                "params": {"params": {"entry_max_ask": 0.50, "order_size": 5.0}},
            },
            {
                "jsonrpc": "2.0",
                "id": 4,
                "method": "on_tick",
                "params": {
                    "ctx": {"now_ms": 10, "kill_switch_triggered": False, "positions": {}},
                    "book": {
                        "venue": "polymarket",
                        "market_id": "PM1",
                        "outcome": "no",
                        "timestamp_ms": 10,
                        "bids": [{"price": 0.45, "size": 20.0}],
                        "asks": [{"price": 0.49, "size": 20.0}],
                    },
                },
            },
            {"jsonrpc": "2.0", "id": 5, "method": "unknown_method", "params": {}},
            {"jsonrpc": "2.0", "id": 6, "method": "shutdown", "params": {}},
        ]
        stdin = io.StringIO("\n".join(json.dumps(r) for r in requests) + "\n")
        stdout = io.StringIO()
        JsonRpcWorker(ReferenceBinaryArbStrategy()).serve(stdin=stdin, stdout=stdout)
        responses = [json.loads(line) for line in stdout.getvalue().splitlines()]
        self.assertEqual(len(responses), 6)
        self.assertEqual(responses[0]["result"]["strategy_id"], "py_binary_arb")
        self.assertEqual(responses[3]["result"]["intents"][0]["outcome"], "no")
        self.assertEqual(responses[3]["result"]["intents"][0]["quantity"], 5.0)
        self.assertEqual(responses[4]["error"]["code"], -32601)
        self.assertTrue(responses[5]["result"]["ok"])

        stderr = io.StringIO()
        err_resp, should_exit = JsonRpcWorker(ExplodingStrategy(), stderr=stderr).handle_request(
            json.dumps(requests[3])
        )
        self.assertFalse(should_exit)
        self.assertEqual(err_resp["error"]["code"], -32000)
        self.assertIn("strategy exploded", err_resp["error"]["message"])
        self.assertIn("strategy exploded", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
