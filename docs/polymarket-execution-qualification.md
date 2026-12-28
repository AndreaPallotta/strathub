# Polymarket execution qualification

Verified against venue documentation in December 2026. StratHub's current
Polymarket shadow feed reads the international Gamma and CLOB APIs. The
Polymarket US retail API is a separate venue surface. Confirm which account
the operator intends to use before implementing private account access or
routing. A matching event title alone does not establish equivalent settlement
terms or a tradable instrument mapping.

## Account and API

| Account | Authentication and order identifiers | Paper and sandbox path |
| --- | --- | --- |
| Polymarket US retail | A verified app account creates a Key ID and secret in the developer portal. Private requests use Ed25519 signing. Orders identify the instrument by market slug. Retail v2 bids, asks and prices refer to the YES book. [Authentication](https://docs.polymarket.us/api-reference/authentication) · [Order v2 contract](https://docs.polymarket.us/api-reference/orders-v2/create-order-v2) | The retail documentation says there is no sandbox. Use keyless public market data for paper and local fixtures for private lifecycle tests. [Retail test guidance](https://docs.polymarket.us/getting-started/build-with-ai/codex) |
| Polymarket international | Documented wallet/signer authentication and CLOB API credentials apply to international trading. The market version selects the outcome identifier. CTF v1 uses the outcome token ID and Protocol v2 uses the outcome position ID. The Gamma market ID identifies metadata and the condition ID identifies the proposition in other endpoints. [Trading authentication](https://docs.polymarket.com/trading/quickstart) · [Market identifiers](https://docs.polymarket.com/market-data/market-details) | The public CLOB trading quickstart uses the funded environment. A segregated CLOB order sandbox for this account has not been verified. The separately documented RFQ partner testing environment requires its own onboarding. [Partner RFQ testing](https://docs.polymarket.com/partners/rfq-trades) |
| Polymarket US institutional | Separate onboarding, scoped credentials and participant context where required. Institutional preproduction order-book examples do not establish retail sandbox access or permission to test order entry. [Institutional API](https://docs.polymarket.us/institutional/orderbook/overview) | Use only an environment and test permissions explicitly assigned by the venue for the account. |

## Read-only verification

- US retail public discovery uses `GET /v1/markets` on
  `gateway.polymarket.us`. The market metadata and book can be read by slug
  through `/v1/market/slug/{slug}` and `/v1/markets/{slug}/book`. Check the
  instrument's proposition, listed outcomes, market state, bid, ask, increment
  and settlement rules. During qualification the public discovery endpoint
  returned active market slugs without credentials. [Market metadata](https://docs.polymarket.us/api-reference/markets/get-market-by-slug) · [Market book](https://docs.polymarket.us/api-reference/markets/get-market-book)
- US retail private read-only checks may use the order, position and balance
  GET endpoints on `api.polymarket.us` after the operator confirms the account
  and authorizes those reads. Return counts and reconciliation status and keep
  authentication headers out of diagnostic output. [Open orders](https://docs.polymarket.us/api-reference/orders-v2/get-open-orders-v2) · [Positions authentication example](https://docs.polymarket.us/api-reference/authentication) · [Balances](https://docs.polymarket.us/api-reference/account/get-account-balances)
- For international paper, continue using public Gamma discovery and CLOB
  quotes. During qualification Gamma returned versioned market metadata without
  credentials. A private read must pin the correct account and venue surface.
  Check the venue's documented eligibility for the intended execution location
  before any future trading plan. [Market details](https://docs.polymarket.com/market-data/market-details) · [Eligibility endpoint](https://docs.polymarket.com/api-reference/geoblock)

## Lifecycle rehearsal

Use local HTTP and stream fixtures for the selected API. Exercise submit
acknowledgment, rejection, partial fills, cancel/fill races, duplicate intents,
ambiguous timeouts, and rehydration from open orders and positions after restart.
Reconcile realized fees, settled balances and remaining exposure. Cover the
documented tick and order quantity units and reject a mismapped outcome before
routing. For live market data, use the local paper simulator.

A separate approval is required for funded venue operations. Before requesting
a funded canary, record the selected account and market surface, independently
verify the position and open-order snapshot, and complete the guarded lifecycle,
limit and kill-switch evidence. No account identity or private venue access was
verified as part of this qualification.

## StratHub target

The operator selected Polymarket US retail. To rehearse an IOC order lifecycle
using conservative demo-sized limits and a new local report, run the checked-in
fixture:

```sh
strathub polymarket-us-rehearse \
  --fixture crates/strathub-cli/tests/fixtures/polymarket-us-rehearsal-v1.json \
  --journal /tmp/new-polymarket-us-rehearsal.json
```

The command serializes the retail v2 YES-book order bodies and processes
normalized fixtures only. It treats an ambiguous submission as unresolved,
keeps halt state through restart, and checks identity, remaining quantity, cash,
fees and settlement. This qualifies local rehearsal behavior. Private account
connectivity and any funded trial have separate acceptance.
[Retail v2 order schema](https://docs.polymarket.us/api-reference/orders-v2/create-order-v2)
