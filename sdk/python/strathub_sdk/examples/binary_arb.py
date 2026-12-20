"""Reference typed binary arbitrage/value strategy running over stdio JSON-RPC."""

from __future__ import annotations

from strathub_sdk.models import (
    OrderBookSnapshot,
    OrderIntent,
    OrderSide,
    StrategyContext,
)
from strathub_sdk.worker import Strategy, run_stdio_worker


class ReferenceBinaryArbStrategy(Strategy):
    """Buys YES/NO contracts below `entry_max_ask` and sells exits above `exit_min_bid`."""

    def __init__(self, params: dict[str, float] | None = None) -> None:
        defaults = {
            "entry_max_ask": 0.48,
            "exit_min_bid": 0.62,
            "order_size": 10.0,
            "max_position": 30.0,
        }
        if params:
            defaults.update(params)
        super().__init__("py_binary_arb", "Python Reference Binary Arb", defaults)

    def on_tick(self, ctx: StrategyContext, book: OrderBookSnapshot) -> list[OrderIntent]:
        entry_max_ask = self.get_param("entry_max_ask", 0.48)
        exit_min_bid = self.get_param("exit_min_bid", 0.62)
        order_size = self.get_param("order_size", 10.0)
        max_position = self.get_param("max_position", 30.0)

        held = ctx.held_quantity(book.venue, book.market_id, book.outcome)
        intents: list[OrderIntent] = []

        # Exit positions even if kill switch is active.
        if held > 0.0 and book.best_bid is not None and book.best_bid.price >= exit_min_bid:
            sell_qty = min(order_size, held, book.best_bid.size)
            if sell_qty > 0.0:
                intents.append(
                    OrderIntent(
                        strategy_id=self.strategy_id,
                        venue=book.venue,
                        market_id=book.market_id,
                        outcome=book.outcome,
                        side=OrderSide.SELL,
                        quantity=sell_qty,
                        limit_price=book.best_bid.price,
                        reason=f"py exit bid={book.best_bid.price:.3f} >= {exit_min_bid:.3f}",
                    )
                )

        if (
            not ctx.kill_switch_triggered
            and held < max_position
            and book.best_ask is not None
            and book.best_ask.price <= entry_max_ask
        ):
            buy_qty = min(order_size, max_position - held, book.best_ask.size)
            if buy_qty > 0.0:
                intents.append(
                    OrderIntent(
                        strategy_id=self.strategy_id,
                        venue=book.venue,
                        market_id=book.market_id,
                        outcome=book.outcome,
                        side=OrderSide.BUY,
                        quantity=buy_qty,
                        limit_price=book.best_ask.price,
                        reason=f"py entry ask={book.best_ask.price:.3f} <= {entry_max_ask:.3f}",
                    )
                )

        return intents


if __name__ == "__main__":
    run_stdio_worker(ReferenceBinaryArbStrategy())
