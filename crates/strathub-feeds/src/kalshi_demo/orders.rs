use super::{FeedError, KalshiDemoClient, Method};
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
    yes_price_dollars: String,
    fee_cost: String,
}

#[derive(Deserialize)]
struct Cancelled {
    order_id: String,
    client_order_id: String,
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

impl KalshiDemoClient {
    /// Place one post-only YES bid for at most five cents with a short venue expiry.
    pub async fn submit_smoke_bid(
        &self,
        ticker: &str,
        client_id: &str,
        cents: u8,
        expires_at: i64,
    ) -> Result<DemoSubmission, FeedError> {
        validate_token(ticker)?;
        validate_token(client_id)?;
        let now = chrono::Utc::now().timestamp();
        if !(1..=5).contains(&cents) || !(now + 12..=now + 60).contains(&expires_at) {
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
        if response.order_id != order_id || response.client_order_id != client_id {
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
