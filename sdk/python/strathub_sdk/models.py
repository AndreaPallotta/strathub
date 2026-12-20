"""Typed binary prediction-market models matching strathub-core JSON schemas."""

from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
import math
from typing import Any


class Venue(str, Enum):
    KALSHI = "kalshi"
    POLYMARKET = "polymarket"


class Outcome(str, Enum):
    YES = "yes"
    NO = "no"

    def complement(self) -> Outcome:
        return Outcome.NO if self == Outcome.YES else Outcome.YES


class OrderSide(str, Enum):
    BUY = "buy"
    SELL = "sell"


def _validate_price(value: float, label: str = "price") -> float:
    fval = float(value)
    if not math.isfinite(fval) or fval < 0.0 or fval > 1.0:
        raise ValueError(f"invalid {label} {value!r}: must be finite and within [0.0, 1.0]")
    return fval


def _validate_positive(value: float, label: str) -> float:
    fval = float(value)
    if not math.isfinite(fval) or fval <= 0.0:
        raise ValueError(f"invalid {label} {value!r}: must be finite and > 0.0")
    return fval


@dataclass(frozen=True)
class PriceLevel:
    price: float
    size: float

    def __post_init__(self) -> None:
        object.__setattr__(self, "price", _validate_price(self.price))
        object.__setattr__(self, "size", _validate_positive(self.size, "size"))


@dataclass(frozen=True)
class OrderBookSnapshot:
    venue: Venue
    market_id: str
    outcome: Outcome
    timestamp_ms: int
    bids: tuple[PriceLevel, ...]
    asks: tuple[PriceLevel, ...]

    @property
    def best_bid(self) -> PriceLevel | None:
        return self.bids[0] if self.bids else None

    @property
    def best_ask(self) -> PriceLevel | None:
        return self.asks[0] if self.asks else None

    @property
    def mid_price(self) -> float | None:
        if self.best_bid is None or self.best_ask is None:
            return None
        return (self.best_bid.price + self.best_ask.price) / 2.0

    @property
    def spread(self) -> float | None:
        if self.best_bid is None or self.best_ask is None:
            return None
        return max(0.0, self.best_ask.price - self.best_bid.price)

    def complement_book(self) -> OrderBookSnapshot:
        bids = tuple(
            sorted(
                (PriceLevel(max(0.0, min(1.0, 1.0 - lvl.price)), lvl.size) for lvl in self.asks),
                key=lambda lvl: lvl.price,
                reverse=True,
            )
        )
        asks = tuple(
            sorted(
                (PriceLevel(max(0.0, min(1.0, 1.0 - lvl.price)), lvl.size) for lvl in self.bids),
                key=lambda lvl: lvl.price,
            )
        )
        return OrderBookSnapshot(
            venue=self.venue,
            market_id=self.market_id,
            outcome=self.outcome.complement(),
            timestamp_ms=self.timestamp_ms,
            bids=bids,
            asks=asks,
        )

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> OrderBookSnapshot:
        bids = tuple(
            sorted(
                (PriceLevel(float(x["price"]), float(x["size"])) for x in raw.get("bids", [])),
                key=lambda lvl: lvl.price,
                reverse=True,
            )
        )
        asks = tuple(
            sorted(
                (PriceLevel(float(x["price"]), float(x["size"])) for x in raw.get("asks", [])),
                key=lambda lvl: lvl.price,
            )
        )
        return cls(
            venue=Venue(raw["venue"]),
            market_id=str(raw["market_id"]),
            outcome=Outcome(raw["outcome"]),
            timestamp_ms=int(raw.get("timestamp_ms", 0)),
            bids=bids,
            asks=asks,
        )


@dataclass(frozen=True)
class OrderIntent:
    strategy_id: str
    venue: Venue
    market_id: str
    outcome: Outcome
    side: OrderSide
    quantity: float
    limit_price: float | None = None
    reason: str = ""

    def __post_init__(self) -> None:
        object.__setattr__(self, "quantity", _validate_positive(self.quantity, "quantity"))
        if self.limit_price is not None:
            object.__setattr__(self, "limit_price", _validate_price(self.limit_price, "limit_price"))

    def to_dict(self) -> dict[str, Any]:
        return {
            "strategy_id": self.strategy_id,
            "venue": self.venue.value,
            "market_id": self.market_id,
            "outcome": self.outcome.value,
            "side": self.side.value,
            "quantity": self.quantity,
            "limit_price": self.limit_price,
            "reason": self.reason,
        }


@dataclass(frozen=True)
class StrategyContext:
    now_ms: int
    kill_switch_triggered: bool
    positions: dict[str, float]

    def held_quantity(self, venue: Venue, market_id: str, outcome: Outcome) -> float:
        key = f"{venue.value}:{market_id}:{outcome.value}"
        return float(self.positions.get(key, 0.0))

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> StrategyContext:
        positions = {str(k): float(v) for k, v in raw.get("positions", {}).items()}
        return cls(
            now_ms=int(raw.get("now_ms", 0)),
            kill_switch_triggered=bool(raw.get("kill_switch_triggered", False)),
            positions=positions,
        )
