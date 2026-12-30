//! Production preflight with a fixed read origin and no write interface.

use super::{DemoBalance, DemoCheckpoint, FeedError, KalshiDemoClient, Signer};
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
}

impl KalshiProductionReadClient {
    /// A locally saved demo checkpoint disallows accidentally reusing its credentials.
    pub fn from_key_file(
        key_id: &str,
        path: &Path,
        demo: &DemoCheckpoint,
    ) -> Result<Self, FeedError> {
        if demo.schema_version != 1 {
            return Err(invalid("unsupported demo checkpoint version"));
        }
        let local_key = KalshiDemoClient::from_key_file(key_id, path)
            .map_err(|_| invalid("invalid Kalshi production read credentials"))?;
        if local_key.owns_checkpoint(demo) {
            return Err(invalid(
                "production preflight cannot use the checkpointed demo key",
            ));
        }
        Ok(Self {
            http: local_key.http,
            key_id: local_key.key_id,
            signer: local_key.signer,
            origin: PRODUCTION_READ_ORIGIN,
        })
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

    #[tokio::test]
    async fn production_preflight_sends_only_scoped_get_requests() {
        use ring::signature;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let key =
            signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let signer = Signer::Ed25519(signature::Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap());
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
            for (path, reply) in [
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
                    r#"{"market":{"ticker":"FIXTURE-A","market_type":"binary","status":"active","exchange_index":0}}"#,
                ),
                (
                    "/trade-api/v2/portfolio/orders?subaccount=0&status=resting&limit=1",
                    r#"{"orders":[],"cursor":""}"#,
                ),
                (
                    "/trade-api/v2/portfolio/positions?subaccount=0&count_filter=position&limit=1",
                    r#"{"market_positions":[],"cursor":"unread-page"}"#,
                ),
                (
                    "/trade-api/v2/exchange/status",
                    r#"{"exchange_active":true,"trading_active":true,"exchange_index_statuses":[{"exchange_index":0,"exchange_active":true,"trading_active":false}]}"#,
                ),
            ] {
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
                assert!(request
                    .to_ascii_lowercase()
                    .contains("kalshi-access-signature:"));
                assert!(request
                    .to_ascii_lowercase()
                    .contains("kalshi-access-key: fixture-read"));
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let report = client.check("fixture account", "FIXTURE-A").await.unwrap();
        assert_eq!(report.market_ticker, "FIXTURE-A");
        assert!(!report.primary_account_flat);
        assert!(!report.market_trading_active);
        assert!(!report.production_armed);
        server.await.unwrap();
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
