use crate::error::FeedError;
use reqwest::header::RETRY_AFTER;
use reqwest::StatusCode;
use std::time::Duration;
use strathub_core::Venue;

/// Exponential backoff configuration for public market-data HTTP requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay_ms: 200,
            max_delay_ms: 5_000,
        }
    }
}

impl RetryPolicy {
    /// Computes backoff duration for zero-based `attempt`, honoring `Retry-After` if larger.
    pub fn delay_for_attempt(&self, attempt: u32, retry_after_secs: Option<u64>) -> Duration {
        let shift = attempt.min(16);
        let backoff_ms = self
            .base_delay_ms
            .saturating_mul(1u64.checked_shl(shift).unwrap_or(u64::MAX))
            .min(self.max_delay_ms);
        let header_ms = retry_after_secs
            .unwrap_or(0)
            .saturating_mul(1_000)
            .min(self.max_delay_ms);
        Duration::from_millis(backoff_ms.max(header_ms))
    }
}

fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
}

/// Fetches UTF-8 response body from `url` with retry on HTTP 429, 5xx, and transport errors.
pub async fn get_text_with_retry(
    client: &reqwest::Client,
    venue: Venue,
    url: &str,
    policy: &RetryPolicy,
) -> Result<String, FeedError> {
    let max_attempts = policy.max_attempts.max(1);
    let mut last_err: Option<FeedError> = None;

    for attempt in 0..max_attempts {
        match client.get(url).send().await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    return resp
                        .text()
                        .await
                        .map_err(|e| FeedError::Http(e.to_string()));
                }
                if status == StatusCode::TOO_MANY_REQUESTS {
                    let retry_after = parse_retry_after_secs(resp.headers());
                    let delay = policy.delay_for_attempt(attempt, retry_after);
                    if attempt + 1 < max_attempts {
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    return Err(FeedError::RateLimited {
                        venue,
                        retry_after_ms: delay.as_millis() as u64,
                    });
                }
                let body = resp.text().await.unwrap_or_default();
                let err = FeedError::HttpStatus {
                    venue,
                    status: status.as_u16(),
                    body,
                };
                if status.is_server_error() && attempt + 1 < max_attempts {
                    last_err = Some(err);
                    tokio::time::sleep(policy.delay_for_attempt(attempt, None)).await;
                    continue;
                }
                return Err(err);
            }
            Err(e) => {
                let err = FeedError::Http(e.to_string());
                if attempt + 1 < max_attempts {
                    last_err = Some(err);
                    tokio::time::sleep(policy.delay_for_attempt(attempt, None)).await;
                    continue;
                }
                return Err(err);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| FeedError::Http("request exhausted retries".to_string())))
}
