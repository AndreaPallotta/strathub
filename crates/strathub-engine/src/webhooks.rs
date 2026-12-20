use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

/// Supported webhook delivery formats for fill and kill-switch alerts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebhookPlatform {
    Discord,
    Slack,
    Generic,
}

/// Optional webhook configuration attached to a running engine daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookConfig {
    pub url: String,
    pub platform: WebhookPlatform,
    pub notify_on_fill: bool,
    pub notify_on_kill_switch: bool,
}

/// Async HTTP webhook alert dispatcher using verified TLS.
#[derive(Debug, Clone)]
pub struct WebhookNotifier {
    client: reqwest::Client,
}

impl Default for WebhookNotifier {
    fn default() -> Self {
        Self::new()
    }
}

impl WebhookNotifier {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_default();
        Self { client }
    }

    /// Formats a structured alert body for Discord, Slack, or generic webhook endpoints.
    pub fn build_payload(platform: WebhookPlatform, title: &str, message: &str) -> Value {
        match platform {
            WebhookPlatform::Discord => json!({
                "embeds": [{
                    "title": title,
                    "description": message,
                }]
            }),
            WebhookPlatform::Slack => json!({
                "text": format!("*{title}*\n{message}")
            }),
            WebhookPlatform::Generic => json!({
                "title": title,
                "message": message,
            }),
        }
    }

    /// Sends an HTTP POST webhook alert, validating scheme and HTTP success status.
    pub async fn send_alert(
        &self,
        url: &str,
        platform: WebhookPlatform,
        title: &str,
        message: &str,
    ) -> Result<(), String> {
        let trimmed = url.trim();
        if !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
            return Err("webhook URL must start with http:// or https://".to_string());
        }
        let body = Self::build_payload(platform, title, message);
        let resp = self
            .client
            .post(trimmed)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("webhook send failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("webhook returned HTTP {}", resp.status()));
        }
        Ok(())
    }
}
