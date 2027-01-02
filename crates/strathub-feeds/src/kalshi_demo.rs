use crate::FeedError;
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{header::HeaderValue, Method, Response, StatusCode};
use ring::{digest, rand::SystemRandom, signature};
use rustls_pki_types::{pem::PemObject, PrivateKeyDer};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};
use tokio::{sync::Mutex, time::Instant};
use zeroize::Zeroizing;

mod orders;
pub use orders::{
    DemoFill, DemoMarketIdentity, DemoOrderState, DemoSubmission, KalshiDemoMarketData,
};

const DEMO_TRADING_ORIGIN: &str = "https://external-api.demo.kalshi.co";
const DEMO_READ_ORIGIN: &str = "https://external-api-read.demo.kalshi.co";
const BASE_PATH: &str = "/trade-api/v2/portfolio";
// The balance endpoint has a separate one-request-per-second bucket on Basic.
const BALANCE_INTERVAL: Duration = Duration::from_millis(1050);

mod production;
pub use production::{KalshiProductionReadClient, ProductionReadiness};

enum Signer {
    Ed25519(signature::Ed25519KeyPair),
    Rsa(signature::RsaKeyPair),
}

impl Signer {
    fn public_fingerprint(&self) -> [u8; 32] {
        use signature::KeyPair;
        let bytes = match self {
            Self::Ed25519(key) => key.public_key().as_ref(),
            Self::Rsa(key) => key.public_key().as_ref(),
        };
        digest::digest(&digest::SHA256, bytes)
            .as_ref()
            .try_into()
            .expect("SHA-256 output is 32 bytes")
    }

    fn from_der(key: &PrivateKeyDer<'_>) -> Result<Self, FeedError> {
        let invalid = || FeedError::InvalidPayload("unsupported Kalshi demo private key".into());
        match key {
            PrivateKeyDer::Pkcs1(key) => signature::RsaKeyPair::from_der(key.secret_pkcs1_der())
                .map(Self::Rsa)
                .map_err(|_| invalid()),
            PrivateKeyDer::Pkcs8(key) => {
                let der = key.secret_pkcs8_der();
                // PKCS#8 v1 Ed25519 keys can omit the public key.
                if let Ok(key) = signature::Ed25519KeyPair::from_pkcs8_maybe_unchecked(der) {
                    return Ok(Self::Ed25519(key));
                }
                signature::RsaKeyPair::from_pkcs8(der)
                    .map(Self::Rsa)
                    .map_err(|_| invalid())
            }
            _ => Err(invalid()),
        }
    }

    fn header(&self, message: &[u8]) -> Result<HeaderValue, FeedError> {
        let encoded = match self {
            Self::Ed25519(key) => STANDARD.encode(key.sign(message)),
            Self::Rsa(key) => {
                let mut buf = vec![0; key.public().modulus_len()];
                key.sign(
                    &signature::RSA_PSS_SHA256,
                    &SystemRandom::new(),
                    message,
                    &mut buf,
                )
                .map_err(|_| {
                    FeedError::InvalidPayload("could not sign Kalshi demo request".into())
                })?;
                STANDARD.encode(buf)
            }
        };
        let mut header = HeaderValue::from_str(&encoded).map_err(|_| {
            FeedError::InvalidPayload("invalid Kalshi demo signature header".into())
        })?;
        header.set_sensitive(true);
        Ok(header)
    }
}

/// Authenticated event-contract requests on a fixed demo API origin.
pub struct KalshiDemoClient {
    read_origin: String,
    trading_origin: String,
    http: reqwest::Client,
    key_id: HeaderValue,
    signer: Signer,
    next_balance_read: Mutex<Option<Instant>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct DemoBalance {
    pub balance: i64,
    pub portfolio_value: i64,
}

#[derive(Deserialize)]
struct OrdersPage {
    orders: Vec<DemoOrder>,
    cursor: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DemoOrder {
    order_id: String,
    ticker: String,
    book_side: String,
    yes_price_dollars: String,
    remaining_count_fp: String,
}

#[derive(Deserialize)]
struct PositionsPage {
    market_positions: Vec<DemoPosition>,
    cursor: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DemoPosition {
    ticker: String,
    exchange_index: i64,
    position_fp: String,
    market_exposure_dollars: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DemoCheckpoint {
    schema_version: u32,
    key_fingerprint: [u8; 32],
    balance_cents: i64,
    resting_orders: BTreeMap<String, DemoOrder>,
    positions: Vec<DemoPosition>,
}

/// Standalone private checkpoint used by the read-only production preflight.
/// Preserve the original account fields for the demo journal and settlement tools.
#[derive(Serialize, Deserialize)]
pub struct DemoIdentityCheckpoint {
    #[serde(flatten)]
    account: DemoCheckpoint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signing_key_fingerprint: Option<[u8; 32]>,
}

impl DemoIdentityCheckpoint {
    /// A legacy file can still be checked against the demo account. Production
    /// verification always requires the separately recorded signing identity.
    pub fn matches_demo(&self, current: &Self) -> bool {
        self.account == current.account
            && (self.signing_key_fingerprint.is_none()
                || self.signing_key_fingerprint == current.signing_key_fingerprint)
    }
}

impl DemoCheckpoint {
    /// Structural constraints for a private checkpoint read back from disk.
    pub fn is_primary_checkpoint(&self) -> bool {
        self.schema_version == 1
            && self.balance_cents >= 0
            && self.positions.iter().all(|p| p.exchange_index == 0)
    }

    pub fn available_cents(&self) -> i64 {
        self.balance_cents
    }

    pub fn has_resting_orders(&self) -> bool {
        !self.resting_orders.is_empty()
    }

    pub fn positions(&self) -> impl Iterator<Item = (&str, &str)> {
        self.positions
            .iter()
            .map(|p| (p.ticker.as_str(), p.position_fp.as_str()))
    }

    pub fn same_account_as(&self, other: &Self) -> bool {
        self.schema_version == other.schema_version && self.key_fingerprint == other.key_fingerprint
    }

    pub fn is_flat_with_available_cash(&self, minimum_cents: i64) -> bool {
        self.resting_orders.is_empty()
            && self.positions.is_empty()
            && self.balance_cents >= minimum_cents
    }
}

#[derive(Debug, Deserialize)]
pub struct DemoSettlement {
    pub ticker: String,
    pub exchange_index: i64,
    pub market_result: String,
    pub yes_count_fp: String,
    pub no_count_fp: String,
    pub settled_time: chrono::DateTime<chrono::Utc>,
    pub revenue_dollars: String,
}

#[derive(Debug, Serialize)]
pub struct DemoAccountCheck {
    pub environment: &'static str,
    pub balance_cents: i64,
    pub portfolio_value_cents: i64,
    pub resting_orders: usize,
    pub occupied_markets: usize,
}

impl KalshiDemoClient {
    pub fn from_key_file(key_id: &str, path: &Path) -> Result<Self, FeedError> {
        let pem = Zeroizing::new(std::fs::read_to_string(path).map_err(|error| {
            FeedError::Io(format!("read Kalshi demo key file: {}", error.kind()))
        })?);
        let key = PrivateKeyDer::from_pem_slice(pem.as_bytes())
            .map(Zeroizing::new)
            .map_err(|_| FeedError::InvalidPayload("invalid Kalshi demo private key PEM".into()))?;
        Self::new(key_id, Signer::from_der(&key)?)
    }

    fn new(key_id: &str, signer: Signer) -> Result<Self, FeedError> {
        let mut key_id = HeaderValue::from_str(key_id)
            .ok()
            .filter(|key| !key.is_empty())
            .ok_or_else(|| FeedError::InvalidPayload("invalid Kalshi demo key ID".into()))?;
        key_id.set_sensitive(true);
        let http = reqwest::Client::builder()
            // Keep Nagle's algorithm disabled for order, reduction and cancel requests.
            .tcp_nodelay(true)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| FeedError::Http("could not initialize Kalshi demo client".into()))?;
        Ok(Self {
            read_origin: DEMO_READ_ORIGIN.into(),
            trading_origin: DEMO_TRADING_ORIGIN.into(),
            http,
            key_id,
            signer,
            next_balance_read: Mutex::new(None),
        })
    }

    async fn get<T: DeserializeOwned>(
        &self,
        endpoint: &'static str,
        query: &[(&str, &str)],
    ) -> Result<T, FeedError> {
        let mut backoff = [1, 2, 4].into_iter();
        loop {
            if endpoint == "balance" {
                let mut next_read = self.next_balance_read.lock().await;
                if let Some(next) = *next_read {
                    tokio::time::sleep_until(next).await;
                }
                *next_read = Some(Instant::now() + BALANCE_INTERVAL);
            }
            let response = self.send(Method::GET, endpoint, query, None).await?;
            if response.status() == StatusCode::TOO_MANY_REQUESTS {
                if let Some(seconds) = backoff.next() {
                    drop(response);
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                    continue;
                }
            }
            return Self::decode(endpoint, response).await;
        }
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        endpoint: &str,
        query: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) -> Result<T, FeedError> {
        let submission = method == Method::POST && endpoint == "events/orders";
        let response = self.send(method, endpoint, query, body).await?;
        if submission && !response.status().is_success() {
            // Do not echo the venue body or classify rate limits as order rejections.
            return Err(FeedError::HttpStatus {
                venue: strathub_core::Venue::Kalshi,
                status: response.status().as_u16(),
                body: "Kalshi demo order submission".into(),
            });
        }
        Self::decode(endpoint, response).await
    }

    async fn send(
        &self,
        method: Method,
        endpoint: &str,
        query: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) -> Result<Response, FeedError> {
        let path = format!("{BASE_PATH}/{endpoint}");
        let timestamp = chrono::Utc::now().timestamp_millis().to_string();
        let header = self
            .signer
            .header(format!("{timestamp}{method}{path}").as_bytes())?;
        let origin = if method == Method::GET {
            &self.read_origin
        } else {
            &self.trading_origin
        };
        let submission = method == Method::POST && endpoint == "events/orders";
        let mut request = self
            .http
            .request(method, format!("{origin}{path}"))
            .query(query)
            .header("KALSHI-ACCESS-KEY", self.key_id.clone())
            .header("KALSHI-ACCESS-TIMESTAMP", timestamp)
            .header("KALSHI-ACCESS-SIGNATURE", header);
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await.map_err(|error| {
            if submission && (error.is_connect() || error.is_timeout() || error.is_request()) {
                FeedError::DemoSubmissionTransport
            } else {
                FeedError::Http(format!("Kalshi demo {endpoint} request failed"))
            }
        })
    }

    async fn decode<T: DeserializeOwned>(
        endpoint: &str,
        response: Response,
    ) -> Result<T, FeedError> {
        let status = response.status();
        if !status.is_success() {
            return Err(FeedError::Http(format!(
                "Kalshi demo {endpoint} returned {status}"
            )));
        }
        response
            .json()
            .await
            .map_err(|_| FeedError::Json(format!("invalid Kalshi demo {endpoint} response")))
    }

    /// Reads the primary account's unique settlement for the requested demo market.
    pub async fn settlement(&self, ticker: &str) -> Result<DemoSettlement, FeedError> {
        #[derive(Deserialize)]
        struct Page {
            settlements: Vec<DemoSettlement>,
            cursor: String,
        }
        let mut page: Page = self
            .get(
                "settlements",
                &[("ticker", ticker), ("subaccount", "0"), ("limit", "2")],
            )
            .await?;
        if page.cursor.is_empty()
            && page.settlements.len() == 1
            && page.settlements[0].ticker == ticker
        {
            return Ok(page.settlements.remove(0));
        }
        Err(FeedError::InvalidPayload(
            "Kalshi demo did not return one unique settlement for the requested ticker".into(),
        ))
    }

    pub async fn check_account(&self) -> Result<DemoAccountCheck, FeedError> {
        let (balance, state) = self.account_state().await?;
        Ok(DemoAccountCheck {
            environment: "kalshi_demo",
            balance_cents: balance.balance,
            portfolio_value_cents: balance.portfolio_value,
            resting_orders: state.resting_orders.len(),
            occupied_markets: state.positions.len(),
        })
    }

    /// Reads twice so a changing account cannot be accepted as an initial checkpoint.
    pub async fn reconciliation_checkpoint(&self) -> Result<DemoCheckpoint, FeedError> {
        let (_, first) = self.account_state().await?;
        let (_, second) = self.account_state().await?;
        if first != second {
            return Err(FeedError::InvalidPayload(
                "Kalshi demo account changed during reconciliation".into(),
            ));
        }
        Ok(second)
    }

    /// Bind control operations to the same demo key without querying the venue.
    pub fn owns_checkpoint(&self, checkpoint: &DemoCheckpoint) -> bool {
        checkpoint.schema_version == 1 && checkpoint.key_fingerprint == self.key_fingerprint()
    }

    pub async fn identity_checkpoint(&self) -> Result<DemoIdentityCheckpoint, FeedError> {
        Ok(DemoIdentityCheckpoint {
            account: self.reconciliation_checkpoint().await?,
            signing_key_fingerprint: Some(self.signer.public_fingerprint()),
        })
    }

    fn key_fingerprint(&self) -> [u8; 32] {
        let mut fingerprint = [0; 32];
        fingerprint
            .copy_from_slice(digest::digest(&digest::SHA256, self.key_id.as_bytes()).as_ref());
        fingerprint
    }

    async fn account_state(&self) -> Result<(DemoBalance, DemoCheckpoint), FeedError> {
        let balance: DemoBalance = self.get("balance", &[("subaccount", "0")]).await?;
        let resting_orders = self.resting_orders().await?;
        let positions = self.occupied_markets().await?;
        let checkpoint = DemoCheckpoint {
            schema_version: 1,
            key_fingerprint: self.key_fingerprint(),
            balance_cents: balance.balance,
            resting_orders,
            positions,
        };
        Ok((balance, checkpoint))
    }

    async fn resting_orders(&self) -> Result<BTreeMap<String, DemoOrder>, FeedError> {
        let mut cursor = String::new();
        let mut visited = BTreeSet::new();
        let mut orders = BTreeMap::new();
        for _ in 0..100 {
            let page: OrdersPage = self
                .get(
                    "orders",
                    &[
                        ("subaccount", "0"),
                        ("status", "resting"),
                        ("cursor", cursor.as_str()),
                    ],
                )
                .await?;
            for order in page.orders {
                if orders.insert(order.order_id.clone(), order).is_some() {
                    return Err(FeedError::InvalidPayload(
                        "duplicate Kalshi demo order during reconciliation".into(),
                    ));
                }
            }
            if page.cursor.is_empty() {
                return Ok(orders);
            }
            if !visited.insert(page.cursor.clone()) {
                break;
            }
            cursor = page.cursor;
        }
        Err(FeedError::InvalidPayload(
            "Kalshi demo orders pagination did not finish".into(),
        ))
    }

    async fn occupied_markets(&self) -> Result<Vec<DemoPosition>, FeedError> {
        let mut cursor = String::new();
        let mut visited = BTreeSet::new();
        let mut positions = BTreeMap::new();
        for _ in 0..100 {
            let page: PositionsPage = self
                .get(
                    "positions",
                    &[("subaccount", "0"), ("cursor", cursor.as_str())],
                )
                .await?;
            for position in page.market_positions {
                let quantity: f64 = position
                    .position_fp
                    .parse()
                    .ok()
                    .filter(|q: &f64| q.is_finite())
                    .ok_or_else(|| {
                        FeedError::InvalidPayload("invalid Kalshi demo position quantity".into())
                    })?;
                if quantity != 0.0
                    && positions
                        .insert((position.exchange_index, position.ticker.clone()), position)
                        .is_some()
                {
                    return Err(FeedError::InvalidPayload(
                        "duplicate Kalshi demo position during reconciliation".into(),
                    ));
                }
            }
            if page.cursor.is_empty() {
                return Ok(positions.into_values().collect());
            }
            if !visited.insert(page.cursor.clone()) {
                break;
            }
            cursor = page.cursor;
        }
        Err(FeedError::InvalidPayload(
            "Kalshi demo positions pagination did not finish".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::KeyPair;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn demo_requests_sign_without_query_or_exposing_secrets() {
        let pkcs8 = signature::Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let der = Zeroizing::new(PrivateKeyDer::Pkcs8(pkcs8.as_ref().to_vec().into()));
        let mut client =
            KalshiDemoClient::new("demo-fixture", Signer::from_der(&der).unwrap()).unwrap();
        assert_eq!(client.read_origin, DEMO_READ_ORIGIN);
        assert_eq!(client.trading_origin, DEMO_TRADING_ORIGIN);
        let public = signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
            .unwrap()
            .public_key()
            .as_ref()
            .to_vec();
        let reader = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let writer = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        client.read_origin = format!("http://{}", reader.local_addr().unwrap());
        client.trading_origin = format!("http://{}", writer.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let mut last_balance = None;
            for (method, expected, status, body) in [
                ("GET", "/balance", "429 Too Many Requests", "{}"),
                (
                    "GET",
                    "/balance",
                    "200 OK",
                    r#"{"balance":12345,"portfolio_value":200}"#,
                ),
                (
                    "GET",
                    "/orders",
                    "200 OK",
                    r#"{"orders":[{"order_id":"1","ticker":"GAME-A","book_side":"ask","yes_price_dollars":"0.6000","remaining_count_fp":"1.00"}],"cursor":"another"}"#,
                ),
                (
                    "GET",
                    "/orders",
                    "200 OK",
                    r#"{"orders":[{"order_id":"2","ticker":"GAME-B","book_side":"bid","yes_price_dollars":"0.5000","remaining_count_fp":"3.00"}],"cursor":""}"#,
                ),
                (
                    "GET",
                    "/positions",
                    "200 OK",
                    r#"{"market_positions":[{"ticker":"GAME-A","exchange_index":0,"position_fp":"-1.25","market_exposure_dollars":"0.4000"},{"ticker":"GAME-B","exchange_index":0,"position_fp":"0.00","market_exposure_dollars":"0.0000"}],"cursor":""}"#,
                ),
                (
                    "GET",
                    "/balance",
                    "200 OK",
                    r#"{"balance":12345,"portfolio_value":200}"#,
                ),
                ("GET", "/orders", "200 OK", r#"{"orders":[],"cursor":""}"#),
                (
                    "GET",
                    "/positions",
                    "200 OK",
                    r#"{"market_positions":[],"cursor":""}"#,
                ),
                (
                    "POST",
                    "/events/orders",
                    "201 Created",
                    r#"{"order_id":"order-1","client_order_id":"test-1","fill_count":"0.00","remaining_count":"1.00"}"#,
                ),
                (
                    "DELETE",
                    "/events/orders/order-1",
                    "200 OK",
                    r#"{"order_id":"order-1","reduced_by":"1.00"}"#,
                ),
                (
                    "DELETE",
                    "/events/orders/order-1",
                    "200 OK",
                    r#"{"order_id":"order-1","client_order_id":"different-order","reduced_by":"1.00"}"#,
                ),
                (
                    "GET",
                    "/orders",
                    "200 OK",
                    r#"{"orders":[{"order_id":"order-1","client_order_id":"test-1","status":"canceled","ticker":"GAME-A","fill_count_fp":"0.00","remaining_count_fp":"0.00"}],"cursor":""}"#,
                ),
                ("GET", "/fills", "200 OK", r#"{"fills":[],"cursor":""}"#),
                (
                    "POST",
                    "/events/orders",
                    "429 Too Many Requests",
                    r#"{"internal":"demo-fixture"}"#,
                ),
                (
                    "GET",
                    "/trade-api/v2/markets/GAME-A/orderbook",
                    "200 OK",
                    r#"{"orderbook_fp":{"no_dollars":[["0.6000","2.00"]]}}"#,
                ),
                (
                    "GET",
                    "/trade-api/v2/markets/GAME-A/orderbook",
                    "200 OK",
                    r#"{"orderbook_fp":{"yes_dollars":[["0.5700","0.75"]]}}"#,
                ),
                (
                    "POST",
                    "/events/orders",
                    "201 Created",
                    r#"{"order_id":"order-2","client_order_id":"route-1","fill_count":"0.00","remaining_count":"1.00"}"#,
                ),
                (
                    "POST",
                    "/events/orders",
                    "201 Created",
                    r#"{"order_id":"entry-order","client_order_id":"entry-1","fill_count":"1.00","remaining_count":"0.00"}"#,
                ),
                (
                    "POST",
                    "/events/orders",
                    "201 Created",
                    r#"{"order_id":"order-3","client_order_id":"reduce-1","fill_count":"0.25","remaining_count":"0.00"}"#,
                ),
            ] {
                let listener = if method == "GET" { &reader } else { &writer };
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(stream.read_u8().await.unwrap());
                }
                let request = String::from_utf8(request).unwrap();
                let headers: std::collections::BTreeMap<_, _> = request
                    .lines()
                    .filter_map(|line| {
                        let (key, value) = line.split_once(": ")?;
                        Some((key.to_ascii_lowercase(), value))
                    })
                    .collect();
                assert_eq!(request.split_whitespace().next(), Some(method));
                if method == "POST" {
                    let length = headers["content-length"].parse().unwrap();
                    let mut bytes = vec![0; length];
                    stream.read_exact(&mut bytes).await.unwrap();
                    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    if body["client_order_id"] == "reduce-1" {
                        assert_eq!(body["side"], "ask");
                        assert_eq!(body["count"], "0.50");
                        assert_eq!(body["price"], "0.5000");
                        assert_eq!(body["time_in_force"], "immediate_or_cancel");
                        assert_eq!(body["reduce_only"], true);
                        assert_eq!(body["post_only"], false);
                        assert!(body.get("expiration_time").is_none());
                    } else if body["client_order_id"] == "entry-1" {
                        assert_eq!(body["side"], "bid");
                        assert_eq!(body["count"], "1.00");
                        assert_eq!(body["price"], "0.4200");
                        assert_eq!(body["time_in_force"], "immediate_or_cancel");
                        assert!(body.get("expiration_time").is_none());
                        assert!(body.get("post_only").is_none());
                    } else {
                        assert_eq!(body["side"], "bid");
                        assert_eq!(body["count"], "1.00");
                        let price = if body["client_order_id"] == "route-1" {
                            "0.2500"
                        } else {
                            "0.0500"
                        };
                        assert_eq!(body["price"], price);
                        assert_eq!(body["post_only"], true);
                        assert!(
                            body["expiration_time"].as_i64().unwrap()
                                > chrono::Utc::now().timestamp()
                        );
                    }
                    assert_eq!(body["cancel_order_on_pause"], true);
                    assert_eq!(body["subaccount"], 0);
                }
                let target = request
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap();
                let path = target.split('?').next().unwrap();
                if expected == "/balance" {
                    let signed_at = headers["kalshi-access-timestamp"].parse::<i64>().unwrap();
                    if let Some(last) = last_balance {
                        assert!(signed_at - last >= 1_000);
                    }
                    last_balance = Some(signed_at);
                }
                if expected.starts_with("/trade-api/") {
                    assert_eq!(path, expected);
                    assert!(!headers.contains_key("kalshi-access-key"));
                } else {
                    assert_eq!(path, format!("{BASE_PATH}{expected}"));
                    assert_eq!(headers["kalshi-access-key"], "demo-fixture");
                    if method == "DELETE" {
                        assert!(target.contains("market_ticker=GAME-A"));
                    }
                    let message = format!("{}{method}{path}", headers["kalshi-access-timestamp"]);
                    let signature = STANDARD.decode(headers["kalshi-access-signature"]).unwrap();
                    signature::UnparsedPublicKey::new(&signature::ED25519, &public)
                        .verify(message.as_bytes(), &signature)
                        .unwrap();
                }
                let response = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let account = client.check_account().await.unwrap();
        let second = client.check_account().await.unwrap();
        assert_eq!(second.balance_cents, account.balance_cents);
        let expiration = chrono::Utc::now().timestamp() + 55;
        assert!(client
            .submit_smoke_bid("GAME-A", "test-1", 6, expiration)
            .await
            .is_err());
        let receipt = client
            .submit_smoke_bid("GAME-A", "test-1", 5, expiration)
            .await
            .unwrap();
        assert_eq!(receipt.remaining_count, "1.00");
        client
            .cancel_smoke_bid("GAME-A", "test-1", &receipt.order_id)
            .await
            .unwrap();
        assert!(client
            .cancel_smoke_bid("GAME-A", "test-1", &receipt.order_id)
            .await
            .unwrap_err()
            .to_string()
            .contains("different order"));
        let order = client
            .find_smoke_order("GAME-A", "test-1", expiration - 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order.status, "canceled");
        assert!(client
            .smoke_fills(&order.order_id)
            .await
            .unwrap()
            .is_empty());
        let rejection = client
            .submit_smoke_bid("GAME-A", "test-1", 5, expiration)
            .await
            .unwrap_err()
            .to_string();
        assert!(rejection.contains("429"));
        assert!(!rejection.contains("demo-fixture"));
        assert_eq!(
            client.demo_no_bids("GAME-A").await.unwrap(),
            vec![("0.6000".into(), "2.00".into())]
        );
        assert_eq!(
            client.demo_yes_bids("GAME-A").await.unwrap(),
            vec![("0.5700".into(), "0.75".into())]
        );
        assert_eq!(
            client
                .submit_routed_bid("GAME-A", "route-1", 25, expiration)
                .await
                .unwrap()
                .order_id,
            "order-2"
        );
        let entry = client
            .submit_lifecycle_bid("GAME-A", "entry-1", 42)
            .await
            .unwrap();
        assert_eq!(entry.fill_count, "1.00");
        assert_eq!(entry.remaining_count, "0.00");
        assert!(client
            .submit_reduce_yes("GAME-A", "reduce-1", 50, 101)
            .await
            .is_err());
        let exit = client
            .submit_reduce_yes("GAME-A", "reduce-1", 50, 50)
            .await
            .unwrap();
        assert_eq!(exit.fill_count, "0.25");
        assert_eq!(exit.remaining_count, "0.00");
        task.await.unwrap();
        assert_eq!(account.balance_cents, 12345);
        assert_eq!(account.resting_orders, 2);
        assert_eq!(account.occupied_markets, 1);
        assert!(!serde_json::to_string(&account)
            .unwrap()
            .contains("demo-fixture"));
    }
}
