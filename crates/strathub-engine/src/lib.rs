//! Headless live paper-trading engine daemon for StratHub v3.

pub mod api;
pub mod jobs;
pub mod metrics;
mod nfl_fair;
pub mod python_worker;
mod risk;
pub mod runtime;
pub mod shadow_control;
mod shadow_exits;
pub mod sports;
pub mod types;
pub mod webhooks;

pub use api::{
    build_router, serve_desktop_on_listener, serve_on_listener, serve_on_listener_with_static,
};

pub use metrics::{ProcessMetrics, ProcessMonitor};
pub use python_worker::{PythonWorkerConfig, PythonWorkerStrategy, WorkerError};
pub use runtime::EngineHandle;
pub use shadow_exits::{ShadowExitComparison, ShadowExitSample};
pub use types::{
    BacktestJobRequest, DemoReadiness, EngineConfig, EngineEvent, EngineSnapshot, ExecutionReport,
    LogEntry, OptimizeJobRequest, ReadinessCheck, RiskLimits, ShadowSessionStatus, StrategySummary,
    TradingMode,
};
pub use webhooks::{WebhookConfig, WebhookNotifier, WebhookPlatform};

use strathub_core::CrateInfo;

/// Combined metadata describing the StratHub engine workspace stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineSummary {
    pub core: CrateInfo,
    pub feeds: CrateInfo,
    pub engine: CrateInfo,
    pub venues: &'static [&'static str],
}

/// Returns metadata for the engine and its workspace dependencies.
pub fn engine_summary() -> EngineSummary {
    EngineSummary {
        core: strathub_core::crate_info(),
        feeds: strathub_feeds::crate_info(),
        engine: CrateInfo {
            name: env!("CARGO_PKG_NAME"),
            version: strathub_core::VERSION,
        },
        venues: &strathub_feeds::SUPPORTED_VENUES,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_summary_reports_consistent_versions_and_venues() {
        let summary = engine_summary();
        assert_eq!(summary.core.name, "strathub-core");
        assert_eq!(summary.feeds.name, "strathub-feeds");
        assert_eq!(summary.engine.name, "strathub-engine");
        assert_eq!(summary.core.version, strathub_core::VERSION);
        assert_eq!(summary.feeds.version, strathub_core::VERSION);
        assert_eq!(summary.engine.version, strathub_core::VERSION);
        assert_eq!(summary.venues, &["kalshi", "polymarket"]);
    }
}
