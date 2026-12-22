use crate::FeedError;
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::header::HeaderValue;
use ring::{rand::SystemRandom, signature};
use rustls_pki_types::{pem::PemObject, PrivateKeyDer};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{collections::BTreeSet, path::Path, time::Duration};
use zeroize::Zeroizing;

const DEMO_ORIGIN: &str = "https://external-api.demo.kalshi.co";
const BASE_PATH: &str = "/trade-api/v2/portfolio";

enum Signer {
    Ed25519(signature::Ed25519KeyPair),
    Rsa(signature::RsaKeyPair),
}

impl Signer {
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

/// Authenticated event-contract demo account reads on a fixed demo API origin.
pub struct KalshiDemoClient {
    origin: String,
    http: reqwest::Client,
    key_id: HeaderValue,
    signer: Signer,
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

#[derive(Deserialize)]
struct DemoOrder {
    order_id: String,
}

#[derive(Deserialize)]
struct PositionsPage {
    market_positions: Vec<DemoPosition>,
    cursor: String,
}

#[derive(Deserialize)]
struct DemoPosition {
    ticker: String,
    position_fp: String,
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
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| FeedError::Http("could not initialize Kalshi demo client".into()))?;
        Ok(Self {
            origin: DEMO_ORIGIN.into(),
            http,
            key_id,
            signer,
        })
    }

    async fn get<T: DeserializeOwned>(
        &self,
        endpoint: &'static str,
        query: &[(&str, &str)],
    ) -> Result<T, FeedError> {
        let path = format!("{BASE_PATH}/{endpoint}");
        let timestamp = chrono::Utc::now().timestamp_millis().to_string();
        let header = self
            .signer
            .header(format!("{timestamp}GET{path}").as_bytes())?;
        let response = self
            .http
            .get(format!("{}{path}", self.origin))
            .query(query)
            .header("KALSHI-ACCESS-KEY", self.key_id.clone())
            .header("KALSHI-ACCESS-TIMESTAMP", timestamp)
            .header("KALSHI-ACCESS-SIGNATURE", header)
            .send()
            .await
            .map_err(|_| FeedError::Http(format!("Kalshi demo {endpoint} request failed")))?;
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

    pub async fn check_account(&self) -> Result<DemoAccountCheck, FeedError> {
        let balance: DemoBalance = self.get("balance", &[]).await?;
        let orders = self.count_resting_orders().await?;
        let positions = self.count_occupied_markets().await?;
        Ok(DemoAccountCheck {
            environment: "kalshi_demo",
            balance_cents: balance.balance,
            portfolio_value_cents: balance.portfolio_value,
            resting_orders: orders,
            occupied_markets: positions,
        })
    }

    async fn count_resting_orders(&self) -> Result<usize, FeedError> {
        let mut cursor = String::new();
        let mut visited = BTreeSet::new();
        let mut orders = BTreeSet::new();
        for _ in 0..100 {
            let page: OrdersPage = self
                .get(
                    "orders",
                    &[("status", "resting"), ("cursor", cursor.as_str())],
                )
                .await?;
            orders.extend(page.orders.into_iter().map(|order| order.order_id));
            if page.cursor.is_empty() {
                return Ok(orders.len());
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

    async fn count_occupied_markets(&self) -> Result<usize, FeedError> {
        let mut cursor = String::new();
        let mut visited = BTreeSet::new();
        let mut markets = BTreeSet::new();
        for _ in 0..100 {
            let page: PositionsPage = self
                .get("positions", &[("cursor", cursor.as_str())])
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
                if quantity != 0.0 {
                    markets.insert(position.ticker);
                }
            }
            if page.cursor.is_empty() {
                return Ok(markets.len());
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
    async fn demo_reads_sign_without_query_or_exposing_secrets() {
        let pkcs8 = signature::Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let der = Zeroizing::new(PrivateKeyDer::Pkcs8(pkcs8.as_ref().to_vec().into()));
        let mut client =
            KalshiDemoClient::new("demo-fixture", Signer::from_der(&der).unwrap()).unwrap();
        assert_eq!(client.origin, DEMO_ORIGIN);
        let public = signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
            .unwrap()
            .public_key()
            .as_ref()
            .to_vec();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        client.origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            for (expected, body) in [
                ("/balance", r#"{"balance":12345,"portfolio_value":200}"#),
                (
                    "/orders",
                    r#"{"orders":[{"order_id":"1"}],"cursor":"another"}"#,
                ),
                ("/orders", r#"{"orders":[{"order_id":"2"}],"cursor":""}"#),
                (
                    "/positions",
                    r#"{"market_positions":[{"ticker":"GAME-A","position_fp":"-1.25"},{"ticker":"GAME-B","position_fp":"0.00"}],"cursor":""}"#,
                ),
            ] {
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
                let target = request
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap();
                let path = target.split('?').next().unwrap();
                assert_eq!(path, format!("{BASE_PATH}{expected}"));
                assert_eq!(headers["kalshi-access-key"], "demo-fixture");
                let message = format!("{}GET{path}", headers["kalshi-access-timestamp"]);
                let signature = STANDARD.decode(headers["kalshi-access-signature"]).unwrap();
                signature::UnparsedPublicKey::new(&signature::ED25519, &public)
                    .verify(message.as_bytes(), &signature)
                    .unwrap();
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let account = client.check_account().await.unwrap();
        task.await.unwrap();
        assert_eq!(account.balance_cents, 12345);
        assert_eq!(account.resting_orders, 2);
        assert_eq!(account.occupied_markets, 1);
        assert!(!serde_json::to_string(&account)
            .unwrap()
            .contains("demo-fixture"));
    }
}
