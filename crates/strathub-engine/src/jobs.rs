use crate::runtime::EngineHandle;
use crate::types::{BacktestJobRequest, OptimizeJobRequest};
use std::fs;
use std::path::{Path, PathBuf};
use strathub_core::{
    BacktestConfig, BacktestEngine, BacktestReport, CoreError, CrossVenueArbStrategy,
    MeanReversionMmStrategy, OptimizationConfig, OptimizationReport, ParameterOptimizer, Strategy,
    StrategyParams,
};
use strathub_feeds::{load_recorded_events, to_backtest_events};

fn resolve_dataset_path(dir: &Path, dataset: &str) -> Result<PathBuf, String> {
    if dataset.contains("..") {
        return Err("invalid dataset path: parent traversal not allowed".to_string());
    }
    let candidate = dir.join(dataset);
    if candidate.is_file() {
        return Ok(candidate);
    }
    let direct = Path::new(dataset);
    if direct.is_file() {
        return Ok(direct.to_path_buf());
    }
    Err(format!(
        "dataset '{dataset}' not found in {}",
        dir.display()
    ))
}

fn make_strategy_for_job(
    strategy_id: &str,
    kalshi_market: &str,
    poly_market: &str,
    params: StrategyParams,
) -> Result<Box<dyn Strategy>, CoreError> {
    if strategy_id.contains("mm") || strategy_id.contains("reversion") {
        Ok(Box::new(MeanReversionMmStrategy::new(strategy_id, params)?))
    } else {
        Ok(Box::new(CrossVenueArbStrategy::new(
            strategy_id,
            kalshi_market,
            poly_market,
            None,
            params,
        )?))
    }
}

impl EngineHandle {
    /// Lists recorded `.ndjson`/`.ndjson.gz`/`.jsonl` datasets inside `config.dataset_dir`.
    pub fn list_datasets(&self) -> Vec<String> {
        let dir = self.dataset_dir();
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                if name.ends_with(".ndjson")
                    || name.ends_with(".ndjson.gz")
                    || name.ends_with(".jsonl")
                {
                    Some(name)
                } else {
                    None
                }
            })
            .collect();
        names.sort();
        names
    }

    /// Runs a real event-driven backtest against a recorded dataset.
    pub fn run_backtest_job(&self, req: BacktestJobRequest) -> Result<BacktestReport, String> {
        let path = resolve_dataset_path(&self.dataset_dir(), &req.dataset)?;
        let records = load_recorded_events(&path).map_err(|e| e.to_string())?;
        let events = to_backtest_events(&records);
        let kalshi = req.kalshi_market.as_deref().unwrap_or("KXFED-25DEC-T425");
        let poly = req.poly_market.as_deref().unwrap_or("pm-fed-dec-2025");
        let params = req.params.map(StrategyParams::from_map).unwrap_or_default();
        let mut strat = make_strategy_for_job(&req.strategy_id, kalshi, poly, params)
            .map_err(|e| e.to_string())?;
        let cfg = self.backtest_config();
        BacktestEngine::new(cfg)
            .run(strat.as_mut(), &events)
            .map_err(|e| e.to_string())
    }

    /// Runs a real parallel `rayon` walk-forward optimization against a recorded dataset.
    pub fn run_optimize_job(&self, req: OptimizeJobRequest) -> Result<OptimizationReport, String> {
        let path = resolve_dataset_path(&self.dataset_dir(), &req.dataset)?;
        let records = load_recorded_events(&path).map_err(|e| e.to_string())?;
        let events = to_backtest_events(&records);
        let kalshi = req.kalshi_market.as_deref().unwrap_or("KXFED-25DEC-T425");
        let poly = req.poly_market.as_deref().unwrap_or("pm-fed-dec-2025");
        let cfg = OptimizationConfig {
            backtest: BacktestConfig {
                ..self.backtest_config()
            },
            train_ratio: req.train_ratio.unwrap_or(0.70),
            ..OptimizationConfig::default()
        };
        let opt = ParameterOptimizer::new(cfg).map_err(|e| e.to_string())?;
        opt.run_walk_forward(&events, &req.grids, |params| {
            make_strategy_for_job(&req.strategy_id, kalshi, poly, params)
        })
        .map_err(|e| e.to_string())
    }
}
