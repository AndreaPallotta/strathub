use crate::error::FeedError;
use serde::{Deserialize, Serialize};
use strathub_core::{Outcome, Venue};

/// Explicit mapping tying equivalent binary contracts across Kalshi and Polymarket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketPair {
    pub canonical_id: String,
    pub description: String,
    pub kalshi_ticker: String,
    pub polymarket_market_id: String,
    pub polymarket_yes_token_id: String,
    pub polymarket_no_token_id: String,
    /// Set `true` when Polymarket's YES token corresponds to Kalshi's NO outcome.
    #[serde(default)]
    pub invert_polymarket_outcome: bool,
}

/// Registry of cross-venue market pair mappings used to compare equivalent YES/NO contracts safely.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PairRegistry {
    pairs: Vec<MarketPair>,
}

impl PairRegistry {
    /// Builds a registry from an explicit list of market pairs.
    pub fn from_pairs(pairs: Vec<MarketPair>) -> Self {
        Self { pairs }
    }

    /// Parses a JSON array of [`MarketPair`] definitions.
    pub fn from_json_str(json: &str) -> Result<Self, FeedError> {
        let pairs: Vec<MarketPair> =
            serde_json::from_str(json).map_err(|e| FeedError::Json(e.to_string()))?;
        Ok(Self { pairs })
    }

    /// Returns all registered market pairs.
    pub fn all(&self) -> &[MarketPair] {
        &self.pairs
    }

    /// Looks up a pair by canonical identifier.
    pub fn by_canonical(&self, canonical_id: &str) -> Option<&MarketPair> {
        self.pairs.iter().find(|p| p.canonical_id == canonical_id)
    }

    /// Looks up a pair by Kalshi market ticker.
    pub fn by_kalshi_ticker(&self, ticker: &str) -> Option<&MarketPair> {
        self.pairs.iter().find(|p| p.kalshi_ticker == ticker)
    }

    /// Looks up a pair by Polymarket market identifier.
    pub fn by_polymarket_market(&self, market_id: &str) -> Option<&MarketPair> {
        self.pairs
            .iter()
            .find(|p| p.polymarket_market_id == market_id)
    }

    /// Resolves a Polymarket CLOB token ID to its pair and canonical outcome side.
    pub fn by_polymarket_token(&self, token_id: &str) -> Option<(&MarketPair, Outcome)> {
        for pair in &self.pairs {
            let raw = if pair.polymarket_yes_token_id == token_id {
                Some(Outcome::Yes)
            } else if pair.polymarket_no_token_id == token_id {
                Some(Outcome::No)
            } else {
                None
            };
            if let Some(outcome) = raw {
                let canonical = if pair.invert_polymarket_outcome {
                    outcome.complement()
                } else {
                    outcome
                };
                return Some((pair, canonical));
            }
        }
        None
    }

    /// Maps a venue-specific `(market_id, raw_outcome)` into `(canonical_id, canonical_outcome)`.
    pub fn canonical_outcome(
        &self,
        venue: Venue,
        market_id: &str,
        raw_outcome: Outcome,
    ) -> Result<(String, Outcome), FeedError> {
        match venue {
            Venue::Kalshi => {
                let pair = self
                    .by_kalshi_ticker(market_id)
                    .ok_or_else(|| FeedError::PairNotFound(market_id.to_string()))?;
                Ok((pair.canonical_id.clone(), raw_outcome))
            }
            Venue::Polymarket => {
                let pair = self
                    .by_polymarket_market(market_id)
                    .ok_or_else(|| FeedError::PairNotFound(market_id.to_string()))?;
                let mapped = if pair.invert_polymarket_outcome {
                    raw_outcome.complement()
                } else {
                    raw_outcome
                };
                Ok((pair.canonical_id.clone(), mapped))
            }
        }
    }
}
