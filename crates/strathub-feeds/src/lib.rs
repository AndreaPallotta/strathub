//! Public prediction-market feed adapters, recorder, and replay store for StratHub v3.

use strathub_core::CrateInfo;

/// Prediction-market venues supported by StratHub v3 feeds.
pub const SUPPORTED_VENUES: [&str; 2] = ["kalshi", "polymarket"];

/// Returns metadata for `strathub-feeds`.
pub fn crate_info() -> CrateInfo {
    CrateInfo {
        name: env!("CARGO_PKG_NAME"),
        version: strathub_core::VERSION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_info_matches_core_version() {
        let info = crate_info();
        assert_eq!(info.name, "strathub-feeds");
        assert_eq!(info.version, strathub_core::VERSION);
    }

    #[test]
    fn supported_venues_include_kalshi_and_polymarket() {
        assert!(SUPPORTED_VENUES.contains(&"kalshi"));
        assert!(SUPPORTED_VENUES.contains(&"polymarket"));
    }
}
