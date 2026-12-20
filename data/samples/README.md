# Sample datasets

Recorded, real market data belongs in this directory. The hand-written 2025 sample moved to `data/fixtures/fed_rate_2025_synthetic.ndjson`; it is kept only for deterministic tests.

## Checked in datasets and provenance

Both files below were fetched from public APIs on 2026-12-20. The Kalshi samples use real bid/ask closes; the Polymarket samples use Data API v2 mid-price points. The command synthesizes a narrow book around each Polymarket mid and appends the known venue settlements.

| Dataset | Category | Kalshi market | Polymarket market | Events |
| --- | --- | --- | --- | ---: |
| `fed_decision_dec_2026.ndjson.gz` | FOMC | `KXFEDDECISION-26DEC-H25` | `3215008` | 4,673 |
| `nba_lakers_nuggets_dec_2026.ndjson.gz` | NBA | `KXNBAGAME-26DEC19LALDEN-LAL` | `7597024` | 63 |

## Regenerate the FOMC dataset

After confirming both markets remain available from their public APIs, run:

```sh
cargo run -p strathub-cli -- fetch-pair \
  --kalshi-series KXFEDDECISION \
  --kalshi-market KXFEDDECISION-26DEC-H25 \
  --polymarket-market 3215008 \
  --polymarket-token-id 111662129652828266889360374468657435151479595863413519836161861837506140152890 \
  --kalshi-settled yes --polymarket-settled yes \
  --start-ts 1785369600 --end-ts 1796947200 --period-mins 60 --interval 1h \
  --output data/samples/fed_decision_dec_2026.ndjson.gz
```

## Regenerate the NBA dataset

```sh
cargo run -p strathub-cli -- fetch-pair \
  --kalshi-series KXNBAGAME \
  --kalshi-market KXNBAGAME-26DEC19LALDEN-LAL \
  --polymarket-market 7597024 \
  --polymarket-token-id 840625608983037786157740119476513106804770220077072468898183854054193496064 \
  --kalshi-settled yes --polymarket-settled yes \
  --start-ts 1797638400 --end-ts 1797742800 --period-mins 60 --interval 1h \
  --output data/samples/nba_lakers_nuggets_dec_2026.ndjson.gz
```

`fetch-pair` merges venue events in timestamp order, writes monotonic timestamps and sequence numbers, and appends both settlements. Missing venue history is an error; it is not replaced with fabricated observations. The Data API limits each history request to fifteen days, so longer ranges are divided into bounded requests and paginated. Reproduction may return fewer bars as venues revise or prune history.
