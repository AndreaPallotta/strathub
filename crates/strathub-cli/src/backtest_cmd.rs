use clap::ValueEnum;
use std::path::Path;
use strathub_core::{
    BacktestConfig, BacktestEngine, CrossVenueArbStrategy, MeanReversionMmStrategy,
    OptimizationConfig, ParamGridAxis, ParameterOptimizer, Strategy, StrategyParams,
};
use strathub_feeds::{load_recorded_events, to_backtest_events};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliStrategy {
    Arb,
    Mm,
}

fn parse_param_kv(spec: &str) -> Result<(String, f64), String> {
    let (k, v) = spec
        .split_once('=')
        .ok_or_else(|| format!("invalid --param '{spec}': expected key=value"))?;
    let val = v
        .parse::<f64>()
        .map_err(|_| format!("invalid --param value '{v}' for '{k}'"))?;
    Ok((k.trim().to_string(), val))
}

fn parse_grid_axis(spec: &str) -> Result<ParamGridAxis, String> {
    let parts: Vec<&str> = spec.split(':').collect();
    if parts.len() != 4 {
        return Err(format!(
            "invalid --grid '{spec}': expected name:start:end:step"
        ));
    }
    let start = parts[1]
        .parse::<f64>()
        .map_err(|_| format!("invalid start '{}' in --grid '{spec}'", parts[1]))?;
    let end = parts[2]
        .parse::<f64>()
        .map_err(|_| format!("invalid end '{}' in --grid '{spec}'", parts[2]))?;
    let step = parts[3]
        .parse::<f64>()
        .map_err(|_| format!("invalid step '{}' in --grid '{spec}'", parts[3]))?;
    ParamGridAxis::linspace(parts[0].trim(), start, end, step).map_err(|e| e.to_string())
}

fn build_strategy(
    kind: CliStrategy,
    kalshi_market: &str,
    poly_market: &str,
    params: StrategyParams,
) -> Result<Box<dyn Strategy>, strathub_core::CoreError> {
    match kind {
        CliStrategy::Arb => Ok(Box::new(CrossVenueArbStrategy::new(
            "arb_cli",
            kalshi_market,
            poly_market,
            None,
            params,
        )?)),
        CliStrategy::Mm => Ok(Box::new(MeanReversionMmStrategy::new("mm_cli", params)?)),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_backtest_cmd(
    dataset: &Path,
    strategy_kind: CliStrategy,
    kalshi_market: &str,
    poly_market: &str,
    initial_cash: f64,
    max_exposure: f64,
    param_specs: &[String],
    output: Option<&Path>,
) -> Result<String, String> {
    let records = load_recorded_events(dataset).map_err(|e| e.to_string())?;
    let events = to_backtest_events(&records);

    let mut params = StrategyParams::new();
    for spec in param_specs {
        let (k, v) = parse_param_kv(spec)?;
        params.set(k, v).map_err(|e| e.to_string())?;
    }

    let mut strategy = build_strategy(strategy_kind, kalshi_market, poly_market, params)
        .map_err(|e| e.to_string())?;
    let cfg = BacktestConfig {
        initial_cash_usd: initial_cash,
        max_exposure_usd: max_exposure,
        ..BacktestConfig::default()
    };
    let report = BacktestEngine::new(cfg)
        .run(strategy.as_mut(), &events)
        .map_err(|e| e.to_string())?;

    let mut out = format!(
        "strategy: {} ({})\nevents: {}\ntotal_pnl: ${:.2} (realized=${:.2}, unrealized=${:.2}, fees=${:.2})\ntrades: {} (closing={}, win_rate={:.1}%, profit_factor={:.2})\nmax_drawdown: {:.2}%\nsharpe: {:.3}",
        report.strategy_name,
        report.strategy_id,
        report.events_processed,
        report.metrics.total_pnl_usd,
        report.metrics.realized_pnl_usd,
        report.metrics.unrealized_pnl_usd,
        report.metrics.total_fees_usd,
        report.metrics.total_trades,
        report.metrics.closing_events,
        report.metrics.win_rate * 100.0,
        report.metrics.profit_factor,
        report.metrics.max_drawdown_pct * 100.0,
        report.metrics.sharpe_ratio,
    );
    if let Some(path) = output {
        let (raw, written) = report.save_artifact(path).map_err(|e| e.to_string())?;
        out.push_str(&format!(
            "\nartifact: {} ({written} B written, {raw} B raw)",
            path.display()
        ));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub fn run_optimize_cmd(
    dataset: &Path,
    strategy_kind: CliStrategy,
    kalshi_market: &str,
    poly_market: &str,
    grid_specs: &[String],
    train_ratio: f64,
    top: usize,
) -> Result<String, String> {
    let records = load_recorded_events(dataset).map_err(|e| e.to_string())?;
    let events = to_backtest_events(&records);

    let mut axes = Vec::with_capacity(grid_specs.len());
    for spec in grid_specs {
        axes.push(parse_grid_axis(spec)?);
    }

    let opt = ParameterOptimizer::new(OptimizationConfig {
        train_ratio,
        ..OptimizationConfig::default()
    })
    .map_err(|e| e.to_string())?;

    let report = opt
        .run_walk_forward(&events, &axes, |params| {
            build_strategy(strategy_kind, kalshi_market, poly_market, params)
        })
        .map_err(|e| e.to_string())?;

    let mut lines = vec![format!(
        "walk-forward optimize: {} candidate(s) (train={} events, val={} events)",
        report.candidates_evaluated, report.train_events, report.validation_events
    )];
    for (idx, cand) in report.ranked.iter().take(top.max(1)).enumerate() {
        lines.push(format!(
            "#{} score={:.3} val_pnl=${:.2} val_sharpe={:.3} train_sharpe={:.3} gap={:.3} params={:?}",
            idx + 1,
            cand.score,
            cand.validation_metrics.total_pnl_usd,
            cand.validation_metrics.sharpe_ratio,
            cand.train_metrics.sharpe_ratio,
            cand.overfitting_gap,
            cand.params.as_map(),
        ));
    }
    Ok(lines.join("\n"))
}
