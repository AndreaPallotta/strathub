use super::{FeedError, KalshiDemoClient, Method, DEMO_READ_ORIGIN};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Debug, Deserialize, Serialize)]
pub struct DemoSubmission {
    pub order_id: String,
    pub fill_count: String,
    pub remaining_count: String,
    client_order_id: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DemoOrderState {
    pub order_id: String,
    pub status: String,
    pub fill_count_fp: String,
    pub remaining_count_fp: String,
    client_order_id: String,
    ticker: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DemoFill {
    fill_id: String,
    order_id: String,
    pub count_fp: String,
    pub yes_price_dollars: String,
    pub fee_cost: String,
    pub is_taker: bool,
    pub book_side: String,
    pub ticker: String,
}

#[derive(Deserialize)]
struct Cancelled {
    order_id: String,
    client_order_id: Option<String>,
}

#[derive(Deserialize)]
struct OrderPage {
    orders: Vec<DemoOrderState>,
    cursor: String,
}

#[derive(Deserialize)]
struct FillPage {
    fills: Vec<DemoFill>,
    cursor: String,
}

fn invalid(message: &str) -> FeedError {
    FeedError::InvalidPayload(message.into())
}

fn validate_token(value: &str) -> Result<(), FeedError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(invalid("invalid Kalshi demo ticker or order identifier"));
    }
    Ok(())
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DemoMarketIdentity {
    pub ticker: String,
    pub market_type: String,
    pub status: String,
    pub yes_sub_title: String,
    pub rules_primary: String,
}

impl DemoMarketIdentity {
    pub fn is_open_winner(&self, ticker: &str) -> bool {
        self.ticker == ticker
            && self.market_type == "binary"
            && matches!(self.status.as_str(), "active" | "open")
            && winner_rules(&self.yes_sub_title, &self.rules_primary)
    }
}

pub(super) fn winner_rules(label: &str, rules: &str) -> bool {
    let label = label.trim();
    !label.is_empty()
        && rules
            .to_ascii_lowercase()
            .starts_with(&format!("if {} wins ", label.to_ascii_lowercase()))
}

/// Keyless market discovery and observation pinned to the Kalshi demo origin.
pub struct KalshiDemoMarketData(reqwest::Client);

impl KalshiDemoMarketData {
    pub fn new() -> Result<Self, FeedError> {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .map(Self)
            .map_err(|_| FeedError::Http("could not initialize Kalshi demo public client".into()))
    }

    pub async fn market(&self, ticker: &str) -> Result<DemoMarketIdentity, FeedError> {
        #[derive(Deserialize)]
        struct MarketResponse {
            market: DemoMarketIdentity,
        }
        validate_token(ticker)?;
        let body = public_body(&self.0, DEMO_READ_ORIGIN, &format!("markets/{ticker}")).await?;
        let response: MarketResponse = serde_json::from_str(&body)
            .map_err(|_| FeedError::Json("invalid Kalshi demo market identity".into()))?;
        if !response.market.is_open_winner(ticker) {
            return Err(invalid(
                "Kalshi demo contract is not an open binary YES game-winner market",
            ));
        }
        Ok(response.market)
    }

    pub async fn orderbook(&self, ticker: &str) -> Result<strathub_core::OrderBook, FeedError> {
        read_orderbook(&self.0, DEMO_READ_ORIGIN, ticker).await
    }
}

pub(super) async fn read_orderbook(
    http: &reqwest::Client,
    origin: &str,
    ticker: &str,
) -> Result<strathub_core::OrderBook, FeedError> {
    let observed_at_ms = chrono::Utc::now().timestamp_millis();
    let body = book_body(http, origin, ticker).await?;
    crate::parse_orderbook_response(ticker, &body, observed_at_ms)
        .map_err(|_| invalid("invalid Kalshi demo orderbook"))
}

async fn book_body(
    http: &reqwest::Client,
    origin: &str,
    ticker: &str,
) -> Result<String, FeedError> {
    validate_token(ticker)?;
    public_body(http, origin, &format!("markets/{ticker}/orderbook")).await
}

async fn public_body(
    http: &reqwest::Client,
    origin: &str,
    path: &str,
) -> Result<String, FeedError> {
    let response = http
        .get(format!("{origin}/trade-api/v2/{path}"))
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await
        .map_err(|_| FeedError::Http("Kalshi demo public market request failed".into()))?;
    if !response.status().is_success() {
        return Err(FeedError::Http(format!(
            "Kalshi demo public market returned {}",
            response.status()
        )));
    }
    response
        .text()
        .await
        .map_err(|_| FeedError::Http("could not read Kalshi demo market response".into()))
}

#[derive(Deserialize)]
struct DemoBook {
    #[serde(default)]
    yes_dollars: Vec<(String, String)>,
    #[serde(default)]
    no_dollars: Vec<(String, String)>,
}

impl KalshiDemoClient {
    async fn demo_book(&self, ticker: &str) -> Result<DemoBook, FeedError> {
        #[derive(Deserialize)]
        struct BookResponse {
            orderbook_fp: DemoBook,
        }
        let body = book_body(&self.http, &self.read_origin, ticker).await?;
        let response: BookResponse = serde_json::from_str(&body)
            .map_err(|_| FeedError::Json("invalid Kalshi demo orderbook".into()))?;
        Ok(response.orderbook_fp)
    }

    /// Return NO bids whose complementary prices form the YES ask side.
    pub async fn demo_no_bids(&self, ticker: &str) -> Result<Vec<(String, String)>, FeedError> {
        Ok(self.demo_book(ticker).await?.no_dollars)
    }

    /// Return YES bid prices and sizes in the venue's original fixed-point units.
    pub async fn demo_yes_bids(&self, ticker: &str) -> Result<Vec<(String, String)>, FeedError> {
        Ok(self.demo_book(ticker).await?.yes_dollars)
    }

    /// Read the demo YES book using the same normalization as the paper feed.
    pub async fn demo_orderbook(
        &self,
        ticker: &str,
    ) -> Result<strathub_core::OrderBook, FeedError> {
        read_orderbook(&self.http, &self.read_origin, ticker).await
    }

    /// Place one post-only YES bid for at most five cents with a short venue expiry.
    pub async fn submit_smoke_bid(
        &self,
        ticker: &str,
        client_id: &str,
        cents: u8,
        expires_at: i64,
    ) -> Result<DemoSubmission, FeedError> {
        if !(1..=5).contains(&cents) {
            return Err(invalid("Kalshi demo smoke bid exceeds its price bound"));
        }
        self.submit_routed_bid(ticker, client_id, cents, expires_at)
            .await
    }

    /// Route one post-only YES contract as an expiring demo order.
    pub async fn submit_routed_bid(
        &self,
        ticker: &str,
        client_id: &str,
        cents: u8,
        expires_at: i64,
    ) -> Result<DemoSubmission, FeedError> {
        validate_token(ticker)?;
        validate_token(client_id)?;
        let now = chrono::Utc::now().timestamp();
        if !(1..=99).contains(&cents) || !(now + 12..=now + 60).contains(&expires_at) {
            return Err(invalid(
                "Kalshi demo bid exceeds price or expiration bounds",
            ));
        }
        let response: DemoSubmission = self
            .request(
                Method::POST,
                "events/orders",
                &[],
                Some(json!({
                    "ticker": ticker, "client_order_id": client_id,
                    "side": "bid", "count": "1.00", "price": format!("0.{cents:02}00"),
                    "time_in_force": "good_till_canceled", "post_only": true,
                    "expiration_time": expires_at, "cancel_order_on_pause": true,
                    "self_trade_prevention_type": "taker_at_cross", "subaccount": 0
                })),
            )
            .await?;
        validate_token(&response.order_id)?;
        if response.client_order_id != client_id {
            return Err(invalid(
                "Kalshi demo submit returned a different client order ID",
            ));
        }
        Ok(response)
    }

    /// Submit one IOC YES bid to exercise a supervised demo position lifecycle.
    pub async fn submit_lifecycle_bid(
        &self,
        ticker: &str,
        client_id: &str,
        max_cents: u8,
    ) -> Result<DemoSubmission, FeedError> {
        validate_token(ticker)?;
        validate_token(client_id)?;
        if !(1..=99).contains(&max_cents) {
            return Err(invalid("Kalshi demo lifecycle bid exceeds its price bound"));
        }
        let response: DemoSubmission = self
            .request(
                Method::POST,
                "events/orders",
                &[],
                Some(json!({
                    "ticker": ticker, "client_order_id": client_id,
                    "side": "bid", "count": "1.00", "price": format!("0.{max_cents:02}00"),
                    "time_in_force": "immediate_or_cancel", "cancel_order_on_pause": true,
                    "self_trade_prevention_type": "taker_at_cross", "subaccount": 0
                })),
            )
            .await?;
        validate_token(&response.order_id)?;
        if response.client_order_id != client_id {
            return Err(invalid(
                "Kalshi demo lifecycle bid returned a different client order ID",
            ));
        }
        Ok(response)
    }

    /// Submit an IOC ask that can only reduce an existing demo YES position.
    pub async fn submit_reduce_yes(
        &self,
        ticker: &str,
        client_id: &str,
        floor_cents: u8,
        quantity_hundredths: u16,
    ) -> Result<DemoSubmission, FeedError> {
        validate_token(ticker)?;
        validate_token(client_id)?;
        if !(1..=99).contains(&floor_cents) || !(1..=100).contains(&quantity_hundredths) {
            return Err(invalid(
                "Kalshi demo reduction exceeds price or quantity bounds",
            ));
        }
        let response: DemoSubmission = self
            .request(Method::POST, "events/orders", &[], Some(json!({
                "ticker": ticker, "client_order_id": client_id, "side": "ask",
                "count": format!("{}.{:02}", quantity_hundredths / 100, quantity_hundredths % 100),
                "price": format!("0.{floor_cents:02}00"),
                "time_in_force": "immediate_or_cancel", "reduce_only": true,
                "post_only": false, "cancel_order_on_pause": true,
                "self_trade_prevention_type": "taker_at_cross", "subaccount": 0
            })))
            .await?;
        validate_token(&response.order_id)?;
        if response.client_order_id != client_id {
            return Err(invalid(
                "Kalshi demo reduction returned a different client order ID",
            ));
        }
        Ok(response)
    }

    /// Cancel one identified order in the primary demo account.
    pub async fn cancel_smoke_bid(
        &self,
        ticker: &str,
        client_id: &str,
        order_id: &str,
    ) -> Result<(), FeedError> {
        validate_token(ticker)?;
        validate_token(client_id)?;
        validate_token(order_id)?;
        let response: Cancelled = self
            .request(
                Method::DELETE,
                &format!("events/orders/{order_id}"),
                &[("market_ticker", ticker), ("subaccount", "0")],
                None,
            )
            .await?;
        if response.order_id != order_id
            || response
                .client_order_id
                .as_deref()
                .is_some_and(|id| id != client_id)
        {
            return Err(invalid("Kalshi demo cancel returned a different order"));
        }
        Ok(())
    }

    /// Search recent orders regardless of their lifecycle state.
    pub async fn find_smoke_order(
        &self,
        ticker: &str,
        client_id: &str,
        since: i64,
    ) -> Result<Option<DemoOrderState>, FeedError> {
        validate_token(ticker)?;
        validate_token(client_id)?;
        let mut cursor = String::new();
        let mut seen = BTreeSet::new();
        let mut matched = None;
        let since = since.to_string();
        for _ in 0..100 {
            let page: OrderPage = self
                .get(
                    "orders",
                    &[
                        ("ticker", ticker),
                        ("subaccount", "0"),
                        ("min_ts", &since),
                        ("cursor", &cursor),
                    ],
                )
                .await?;
            for order in page
                .orders
                .into_iter()
                .filter(|order| order.client_order_id == client_id)
            {
                if order.ticker != ticker || matched.is_some() {
                    return Err(invalid("ambiguous Kalshi demo client order ID"));
                }
                validate_token(&order.order_id)?;
                matched = Some(order);
            }
            if page.cursor.is_empty() {
                return Ok(matched);
            }
            if !seen.insert(page.cursor.clone()) {
                break;
            }
            cursor = page.cursor;
        }
        Err(invalid(
            "Kalshi demo order lookup pagination did not finish",
        ))
    }

    pub async fn smoke_fills(&self, order_id: &str) -> Result<Vec<DemoFill>, FeedError> {
        validate_token(order_id)?;
        let mut cursor = String::new();
        let mut seen = BTreeSet::new();
        let mut fill_ids = BTreeSet::new();
        let mut fills = Vec::new();
        for _ in 0..100 {
            let page: FillPage = self
                .get(
                    "fills",
                    &[
                        ("order_id", order_id),
                        ("subaccount", "0"),
                        ("cursor", &cursor),
                    ],
                )
                .await?;
            for fill in page.fills {
                if fill.order_id != order_id || !fill_ids.insert(fill.fill_id.clone()) {
                    return Err(invalid("unexpected or duplicate Kalshi demo fill"));
                }
                fills.push(fill);
            }
            if page.cursor.is_empty() {
                return Ok(fills);
            }
            if !seen.insert(page.cursor.clone()) {
                break;
            }
            cursor = page.cursor;
        }
        Err(invalid("Kalshi demo fill pagination did not finish"))
    }
}
