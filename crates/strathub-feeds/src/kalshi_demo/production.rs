//! Production preflight with a fixed read origin and no write interface.

use super::{
    orders::read_orderbook, DemoBalance, DemoIdentityCheckpoint, FeedError, KalshiDemoClient,
    Signer,
};
use reqwest::header::HeaderValue;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::path::Path;

const PRODUCTION_READ_ORIGIN: &str = "https://external-api-read.kalshi.com";

pub struct KalshiProductionReadClient {
    http: reqwest::Client,
    key_id: HeaderValue,
    signer: Signer,
    origin: &'static str,
}

#[derive(Deserialize)]
struct ApiKeys {
    api_keys: Vec<ApiKey>,
}

#[derive(Deserialize)]
struct ApiKey {
    api_key_id: String,
    name: String,
    scopes: Vec<String>,
    subaccount: Option<u16>,
}

#[derive(Deserialize)]
struct MarketEnvelope {
    market: Market,
}

#[derive(Deserialize)]
struct Market {
    ticker: String,
    market_type: String,
    status: String,
    exchange_index: Option<i64>,
    yes_sub_title: Option<String>,
    rules_primary: Option<String>,
}

#[derive(Deserialize)]
struct ExchangeStatus {
    exchange_active: bool,
    trading_active: bool,
    exchange_index_statuses: Vec<ExchangeIndexStatus>,
}

#[derive(Deserialize)]
struct ExchangeIndexStatus {
    exchange_index: i64,
    exchange_active: bool,
    trading_active: bool,
}

#[derive(Deserialize)]
struct RestingPage {
    orders: Vec<serde::de::IgnoredAny>,
    cursor: String,
}

#[derive(Deserialize)]
struct PositionsPage {
    market_positions: Vec<serde::de::IgnoredAny>,
    cursor: String,
}

#[derive(Serialize)]
pub struct ProductionReadiness {
    environment: &'static str,
    scope: &'static str,
    subaccount: u16,
    market_ticker: String,
    market_status: String,
    account_balance_read: bool,
    primary_account_flat: bool,
    market_trading_active: bool,
    production_armed: bool,
    read_credential_fingerprint: String,
    demo_signer_distinct: bool,
    #[serde(skip)]
    available_cash_cents: i64,
    #[serde(skip)]
    winner: Option<(String, String)>,
}

#[derive(Serialize)]
pub struct ProductionBidRehearsal {
    preflight: ProductionReadiness,
    bid_cents: u8,
    max_cost_cents: i64,
    modeled_fee_cents: i64,
    modeled_cost_cents: i64,
    contracts: u8,
    book_requested_at_ms: i64,
    order_submitted: bool,
}

impl ProductionReadiness {
    fn require_winner(&self) -> Result<&(String, String), FeedError> {
        self.winner
            .as_ref()
            .filter(|_| self.primary_account_flat && self.market_trading_active)
            .ok_or_else(|| {
                invalid(
                    "strategy rehearsal needs a flat account and an active binary winner market",
                )
            })
    }
}

impl ProductionBidRehearsal {
    pub fn verify_same_winner(&self, initial: &ProductionReadiness) -> Result<(), FeedError> {
        if self.preflight.read_credential_fingerprint != initial.read_credential_fingerprint {
            return Err(invalid(
                "production read credential changed during rehearsal",
            ));
        }
        if self.preflight.market_ticker != initial.market_ticker
            || self.preflight.require_winner()? != initial.require_winner()?
        {
            return Err(invalid("production winner market changed during rehearsal"));
        }
        Ok(())
    }
}

impl KalshiProductionReadClient {
    /// A locally saved demo checkpoint disallows accidentally reusing its credentials.
    pub fn from_key_file(
        key_id: &str,
        path: &Path,
        demo: &DemoIdentityCheckpoint,
    ) -> Result<Self, FeedError> {
        let local_key = KalshiDemoClient::from_key_file(key_id, path)
            .map_err(|_| invalid("invalid Kalshi production read credentials"))?;
        Self::separate(local_key, demo)
    }

    fn separate(
        local_key: KalshiDemoClient,
        demo: &DemoIdentityCheckpoint,
    ) -> Result<Self, FeedError> {
        if !demo.account.is_primary_checkpoint() {
            return Err(invalid("unsupported demo checkpoint version"));
        }
        let fingerprint = demo.signing_key_fingerprint.ok_or_else(|| invalid(
            "old demo checkpoint lacks the signing identity. Create a new file with kalshi-demo-check --checkpoint NEW_PATH --initialize-checkpoint",
        ))?;
        if local_key.owns_checkpoint(&demo.account)
            || local_key.signer.public_fingerprint() == fingerprint
        {
            return Err(invalid(
                "production preflight requires both a separate key ID and a separate signing key",
            ));
        }
        Ok(Self {
            http: local_key.http,
            key_id: local_key.key_id,
            signer: local_key.signer,
            origin: PRODUCTION_READ_ORIGIN,
        })
    }

    // Compare reports without publishing an account name, key ID or public key.
    fn read_credential_fingerprint(&self) -> String {
        use ring::digest;
        use std::fmt::Write;
        let mut hash = digest::Context::new(&digest::SHA256);
        hash.update(b"strathub:kalshi:production:primary:read:v1");
        hash.update(&self.signer.public_fingerprint());
        hash.update(self.key_id.as_bytes());
        let mut output = String::with_capacity(64);
        for byte in hash.finish().as_ref() {
            write!(&mut output, "{byte:02x}").expect("writing to a string");
        }
        output
    }

    /// Confirm the expected primary-account read-only key and validate a candidate market.
    pub async fn check(
        &self,
        expected_key_name: &str,
        ticker: &str,
    ) -> Result<ProductionReadiness, FeedError> {
        if expected_key_name.trim().is_empty()
            || ticker.is_empty()
            || ticker.len() > 80
            || !ticker
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(invalid(
                "provide the expected production key name and a valid ticker",
            ));
        }
        let keys: ApiKeys = self.get("/trade-api/v2/api_keys", &[]).await?;
        validate_read_key(&keys, self.key_id.as_bytes(), expected_key_name)?;
        let balance: DemoBalance = self
            .get("/trade-api/v2/portfolio/balance", &[("subaccount", "0")])
            .await?;
        if balance.balance < 0 || balance.portfolio_value < 0 {
            return Err(invalid("invalid production account balances"));
        }
        let path = format!("/trade-api/v2/markets/{ticker}");
        let MarketEnvelope { market } = self.get(&path, &[]).await?;
        if market.ticker != ticker || market.market_type != "binary" {
            return Err(invalid("production market identity or type did not match"));
        }
        let resting: RestingPage = self
            .get(
                "/trade-api/v2/portfolio/orders",
                &[("subaccount", "0"), ("status", "resting"), ("limit", "1")],
            )
            .await?;
        let positions: PositionsPage = self
            .get(
                "/trade-api/v2/portfolio/positions",
                &[
                    ("subaccount", "0"),
                    ("count_filter", "position"),
                    ("limit", "1"),
                ],
            )
            .await?;
        let exchange: ExchangeStatus = self.get("/trade-api/v2/exchange/status", &[]).await?;
        let mut statuses = exchange
            .exchange_index_statuses
            .iter()
            .filter(|status| market.exchange_index == Some(status.exchange_index));
        let market_trading_active = matches!(market.status.as_str(), "active" | "open")
            && exchange.exchange_active
            && exchange.trading_active
            && matches!((statuses.next(), statuses.next()), (Some(status), None)
                if status.exchange_active && status.trading_active);
        let primary_account_flat = resting.orders.is_empty()
            && resting.cursor.is_empty()
            && positions.market_positions.is_empty()
            && positions.cursor.is_empty()
            && balance.portfolio_value == 0;
        let winner = market
            .yes_sub_title
            .zip(market.rules_primary)
            .filter(|(team, rules)| super::orders::winner_rules(team, rules));

        Ok(ProductionReadiness {
            environment: "kalshi_production",
            scope: "read",
            subaccount: 0,
            market_ticker: market.ticker,
            market_status: market.status,
            account_balance_read: true,
            primary_account_flat,
            market_trading_active,
            production_armed: false,
            read_credential_fingerprint: self.read_credential_fingerprint(),
            demo_signer_distinct: true,
            available_cash_cents: balance.balance,
            winner,
        })
    }

    /// Sample public YES depth only after the account and winner market checks.
    pub async fn observe_winner_book(
        &self,
        state: &ProductionReadiness,
    ) -> Result<strathub_core::OrderBook, FeedError> {
        if state.read_credential_fingerprint != self.read_credential_fingerprint() {
            return Err(invalid(
                "production check belongs to a different read credential",
            ));
        }
        state.require_winner()?;
        read_orderbook(&self.http, self.origin, &state.market_ticker).await
    }

    /// Rehearse an explicitly bounded bid with GET requests on the read-only origin.
    pub async fn rehearse_bid(
        &self,
        expected_key_name: &str,
        ticker: &str,
        cents: u8,
        max_cost_cents: i64,
    ) -> Result<ProductionBidRehearsal, FeedError> {
        use strathub_core::{FeeSchedule, LiquidityRole, Price};
        if !(1..=99).contains(&cents) {
            return Err(invalid("production rehearsal bid must be 1 to 99 cents"));
        }
        let bid = Price::from_cents(cents).map_err(|_| invalid("invalid rehearsal price"))?;
        let modeled_fee_cents =
            (FeeSchedule::kalshi_default().calculate_fee(LiquidityRole::Maker, bid, 1.0) * 100.0)
                .round() as i64;
        let modeled_cost_cents = i64::from(cents) + modeled_fee_cents;
        if modeled_cost_cents > max_cost_cents {
            return Err(invalid("modeled cost exceeds the rehearsal cost cap"));
        }
        let preflight = self.check(expected_key_name, ticker).await?;
        if !preflight.primary_account_flat
            || !preflight.market_trading_active
            || preflight.available_cash_cents < modeled_cost_cents
        {
            return Err(invalid("production rehearsal requires an active market and a flat account with sufficient cash"));
        }
        let requested = std::time::Instant::now();
        let book = read_orderbook(&self.http, self.origin, ticker).await?;
        let (Some(best_bid), Some(best_ask)) = (book.best_bid(), book.best_ask()) else {
            return Err(invalid("production rehearsal requires a two-sided book"));
        };
        if requested.elapsed() > std::time::Duration::from_secs(5)
            || bid > best_bid.price
            || best_bid.price >= best_ask.price
            || best_bid.size < 1.0
            || best_ask.size < 1.0
        {
            return Err(invalid(
                "production book cannot support the proposed passive bid",
            ));
        }
        Ok(ProductionBidRehearsal {
            preflight,
            bid_cents: cents,
            max_cost_cents,
            modeled_fee_cents,
            modeled_cost_cents,
            contracts: 1,
            book_requested_at_ms: book.timestamp_ms,
            order_submitted: false,
        })
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, FeedError> {
        let timestamp = chrono::Utc::now().timestamp_millis().to_string();
        let signature = self
            .signer
            .header(format!("{timestamp}GET{path}").as_bytes())?;
        let response = self
            .http
            .get(format!("{}{path}", self.origin))
            .query(query)
            .header("KALSHI-ACCESS-KEY", self.key_id.clone())
            .header("KALSHI-ACCESS-TIMESTAMP", timestamp)
            .header("KALSHI-ACCESS-SIGNATURE", signature)
            .send()
            .await
            .map_err(|_| FeedError::Http("Kalshi production read request failed".into()))?;
        if !response.status().is_success() {
            return Err(FeedError::Http(format!(
                "Kalshi production read returned {}",
                response.status()
            )));
        }
        response
            .json()
            .await
            .map_err(|_| FeedError::Json("invalid Kalshi production read response".into()))
    }
}

fn invalid(message: &str) -> FeedError {
    FeedError::InvalidPayload(message.into())
}

fn validate_read_key(keys: &ApiKeys, key_id: &[u8], expected_name: &str) -> Result<(), FeedError> {
    let mut matching = keys
        .api_keys
        .iter()
        .filter(|key| key.api_key_id.as_bytes() == key_id);
    let (Some(key), None) = (matching.next(), matching.next()) else {
        return Err(invalid(
            "production key was not uniquely returned by the account",
        ));
    };
    if key.name != expected_name
        || key.scopes.as_slice() != ["read"]
        || key.subaccount.is_some_and(|sub| sub != 0)
    {
        return Err(invalid(
            "production preflight needs the named primary-account key with read scope only",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reject_demo_id_or_signer_reuse_before_production_reads() {
        use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
        let demo_key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let prod_key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let local = |id: &str, der: &[u8]| {
            let signer = Signer::Ed25519(Ed25519KeyPair::from_pkcs8(der).unwrap());
            KalshiDemoClient::new(id, signer).unwrap()
        };
        let original = local("demo", demo_key.as_ref());
        let legacy = json!({
            "schema_version":1,"key_fingerprint":original.key_fingerprint(),
            "balance_cents":10000,"resting_orders":{},"positions":[]
        });
        let saved: DemoIdentityCheckpoint = serde_json::from_value(legacy.clone()).unwrap();
        let mut pinned = legacy;
        pinned["signing_key_fingerprint"] = json!(original.signer.public_fingerprint());
        let demo: DemoIdentityCheckpoint = serde_json::from_value(pinned).unwrap();
        let reread: super::super::DemoCheckpoint =
            serde_json::from_value(serde_json::to_value(&demo).unwrap()).unwrap();
        assert_eq!(reread, demo.account);
        assert!(saved.matches_demo(&demo));
        assert!(!demo.matches_demo(&saved));
        let separate = |id: &str, key: &[u8], checkpoint| {
            KalshiProductionReadClient::separate(local(id, key), checkpoint)
        };
        assert!(separate("prod", prod_key.as_ref(), &saved).is_err());
        assert!(separate("demo", prod_key.as_ref(), &demo).is_err());
        assert!(separate("prod", demo_key.as_ref(), &demo).is_err());
        let binding = |id| {
            separate(id, prod_key.as_ref(), &demo)
                .unwrap()
                .read_credential_fingerprint()
        };
        assert_eq!(binding("prod").len(), 64);
        assert_eq!(binding("prod"), binding("prod"));
        assert_ne!(binding("prod"), binding("next"));
    }

    #[tokio::test]
    async fn production_preflight_sends_only_scoped_get_requests() {
        use ring::signature;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        for rehearse in [false, true] {
            let key = signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
                .unwrap();
            let signer =
                Signer::Ed25519(signature::Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap());
            let local = KalshiDemoClient::new("fixture-read", signer).unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let fixture_origin =
                Box::leak(format!("http://{}", listener.local_addr().unwrap()).into_boxed_str());
            let client = KalshiProductionReadClient {
                http: local.http,
                key_id: local.key_id,
                signer: local.signer,
                origin: fixture_origin,
            };
            let server = tokio::spawn(async move {
                let mut replies = vec![
                (
                    "/trade-api/v2/api_keys",
                    r#"{"api_keys":[{"api_key_id":"fixture-read","name":"fixture account","scopes":["read"],"subaccount":0}]}"#,
                ),
                (
                    "/trade-api/v2/portfolio/balance?subaccount=0",
                    r#"{"balance":100,"portfolio_value":0}"#,
                ),
                (
                    "/trade-api/v2/markets/FIXTURE-A",
                    r#"{"market":{"ticker":"FIXTURE-A","market_type":"binary","status":"active","exchange_index":0,"yes_sub_title":"Example","rules_primary":"If Example wins the game, this market resolves to Yes."}}"#,
                ),
                (
                    "/trade-api/v2/portfolio/orders?subaccount=0&status=resting&limit=1",
                    r#"{"orders":[],"cursor":""}"#,
                ),
                (
                    "/trade-api/v2/portfolio/positions?subaccount=0&count_filter=position&limit=1",
                    if rehearse { r#"{"market_positions":[],"cursor":""}"# }
                    else { r#"{"market_positions":[],"cursor":"unread-page"}"# },
                ),
                (
                    "/trade-api/v2/exchange/status",
                    if rehearse {
                        r#"{"exchange_active":true,"trading_active":true,"exchange_index_statuses":[{"exchange_index":0,"exchange_active":true,"trading_active":true}]}"#
                    } else {
                        r#"{"exchange_active":true,"trading_active":true,"exchange_index_statuses":[{"exchange_index":0,"exchange_active":true,"trading_active":false}]}"#
                    },
                ),
            ];
                if rehearse {
                    for _ in 0..2 {
                        replies.push(("/trade-api/v2/markets/FIXTURE-A/orderbook",
                            r#"{"orderbook_fp":{"yes_dollars":[["0.5000","2.00"]],"no_dollars":[["0.4800","2.00"]]}}"#));
                    }
                }
                for (path, reply) in replies {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut bytes = Vec::new();
                    while !bytes.ends_with(b"\r\n\r\n") {
                        bytes.push(stream.read_u8().await.unwrap());
                    }
                    let request = String::from_utf8(bytes).unwrap();
                    assert_eq!(
                        request.lines().next(),
                        Some(format!("GET {path} HTTP/1.1").as_str())
                    );
                    let authenticated = !path.ends_with("/orderbook");
                    assert_eq!(
                        request
                            .to_ascii_lowercase()
                            .contains("kalshi-access-signature:"),
                        authenticated
                    );
                    assert_eq!(
                        request
                            .to_ascii_lowercase()
                            .contains("kalshi-access-key: fixture-read"),
                        authenticated
                    );
                    let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
                    stream.write_all(response.as_bytes()).await.unwrap();
                }
            });
            if rehearse {
                assert!(client
                    .rehearse_bid("fixture account", "FIXTURE-A", 50, 50)
                    .await
                    .is_err());
                let report = client
                    .rehearse_bid("fixture account", "FIXTURE-A", 50, 51)
                    .await
                    .unwrap();
                assert_eq!(report.modeled_cost_cents, 51);
                assert!(!report.order_submitted);
                assert!(!report.preflight.production_armed);
                let encoded = serde_json::to_string(&report).unwrap();
                assert!(!encoded.contains("fixture-read"));
                assert!(!encoded.contains("fixture account"));
                assert!(report.preflight.demo_signer_distinct);
                assert!(report.verify_same_winner(&report.preflight).is_ok());
                let book = client.observe_winner_book(&report.preflight).await.unwrap();
                assert_eq!(book.market_id, "FIXTURE-A");
                let mut changed = report.preflight;
                let fingerprint = std::mem::take(&mut changed.read_credential_fingerprint);
                assert!(client.observe_winner_book(&changed).await.is_err());
                changed.read_credential_fingerprint = fingerprint;
                changed.winner = None;
                assert!(client.observe_winner_book(&changed).await.is_err());
            } else {
                let report = client.check("fixture account", "FIXTURE-A").await.unwrap();
                assert_eq!(report.market_ticker, "FIXTURE-A");
                assert!(!report.primary_account_flat);
                assert!(!report.market_trading_active);
                assert!(!report.production_armed);
                assert!(client.observe_winner_book(&report).await.is_err());
            }
            server.await.unwrap();
        }
    }

    #[test]
    fn rejects_write_scope_duplicate_identity_and_other_subaccounts() {
        let check = |scopes, subaccount, copies: usize| {
            let key = json!({"api_key_id":"example", "name":"preflight", "scopes":scopes, "subaccount":subaccount});
            let keys = serde_json::from_value(json!({"api_keys":vec![key; copies]})).unwrap();
            validate_read_key(&keys, b"example", "preflight")
        };
        assert!(check(vec!["read"], Some(0), 1).is_ok());
        assert!(check(vec!["read", "write"], None, 1).is_err());
        assert!(check(vec!["read"], Some(2), 1).is_err());
        assert!(check(vec!["read"], None, 2).is_err());
        assert!(check(vec!["read"], None, 0).is_err());
    }
}
