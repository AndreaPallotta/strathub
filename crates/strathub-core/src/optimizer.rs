use crate::backtest::{BacktestConfig, BacktestEngine, BacktestEvent, BacktestMetrics};
use crate::error::CoreError;
use crate::strategy::{Strategy, StrategyParams};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

const MAX_AXIS_POINTS: usize = 1_000;

/// One numeric parameter axis for grid search optimization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamGridAxis {
    pub name: String,
    pub values: Vec<f64>,
}

impl ParamGridAxis {
    /// Generates evenly spaced values in `[start, end]` with step `step`.
    pub fn linspace(
        name: impl Into<String>,
        start: f64,
        end: f64,
        step: f64,
    ) -> Result<Self, CoreError> {
        let name = name.into();
        if !start.is_finite() || !end.is_finite() || !step.is_finite() || step <= 0.0 || end < start
        {
            return Err(CoreError::InvalidParam {
                name,
                value: step,
                reason: format!("invalid grid range [{start}, {end}] step={step}"),
            });
        }
        let mut values = Vec::new();
        let mut idx = 0usize;
        loop {
            let v = start + (idx as f64) * step;
            if v > end + step * 1e-6 {
                break;
            }
            if values.len() >= MAX_AXIS_POINTS {
                return Err(CoreError::InvalidParam {
                    name,
                    value: values.len() as f64,
                    reason: format!("grid axis exceeds max {MAX_AXIS_POINTS} points"),
                });
            }
            let clamped = v.min(end);
            let rounded = (clamped * 1e9).round() / 1e9;
            values.push(rounded);
            idx += 1;
        }
        Ok(Self { name, values })
    }
}

/// Configuration controlling train/validation split and overfitting penalty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimizationConfig {
    pub backtest: BacktestConfig,
    pub train_ratio: f64,
    pub overfitting_penalty: f64,
}

impl Default for OptimizationConfig {
    fn default() -> Self {
        Self {
            backtest: BacktestConfig::default(),
            train_ratio: 0.70,
            overfitting_penalty: 0.50,
        }
    }
}

/// Evaluated parameter candidate with train and out-of-sample validation metrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimizationCandidate {
    pub params: StrategyParams,
    pub train_metrics: BacktestMetrics,
    pub validation_metrics: BacktestMetrics,
    pub overfitting_gap: f64,
    pub score: f64,
}

/// Ranked walk-forward optimization result returned by [`ParameterOptimizer`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimizationReport {
    pub train_events: usize,
    pub validation_events: usize,
    pub candidates_evaluated: usize,
    pub ranked: Vec<OptimizationCandidate>,
}

/// Parallel (`rayon`) grid-search and walk-forward parameter optimizer.
#[derive(Debug, Clone)]
pub struct ParameterOptimizer {
    config: OptimizationConfig,
}

impl ParameterOptimizer {
    pub fn new(config: OptimizationConfig) -> Result<Self, CoreError> {
        if !config.train_ratio.is_finite() || config.train_ratio <= 0.1 || config.train_ratio > 0.95
        {
            return Err(CoreError::InvalidParam {
                name: "train_ratio".to_string(),
                value: config.train_ratio,
                reason: "must be within (0.1, 0.95]".to_string(),
            });
        }
        if !config.overfitting_penalty.is_finite() || config.overfitting_penalty < 0.0 {
            return Err(CoreError::InvalidParam {
                name: "overfitting_penalty".to_string(),
                value: config.overfitting_penalty,
                reason: "must be finite and non-negative".to_string(),
            });
        }
        Ok(Self { config })
    }

    /// Expands `axes` into the deterministic Cartesian product of [`StrategyParams`].
    pub fn expand_grid(axes: &[ParamGridAxis]) -> Vec<StrategyParams> {
        let mut grid = vec![StrategyParams::new()];
        for axis in axes {
            if axis.values.is_empty() {
                continue;
            }
            let mut next = Vec::with_capacity(grid.len() * axis.values.len());
            for params in &grid {
                for &val in &axis.values {
                    next.push(params.clone().with_param(&axis.name, val));
                }
            }
            grid = next;
        }
        grid
    }

    /// Evaluates every parameter combination in parallel across train/validation splits.
    pub fn run_walk_forward<F>(
        &self,
        events: &[BacktestEvent],
        axes: &[ParamGridAxis],
        factory: F,
    ) -> Result<OptimizationReport, CoreError>
    where
        F: Fn(StrategyParams) -> Result<Box<dyn Strategy>, CoreError> + Sync,
    {
        if events.len() < 2 {
            return Err(CoreError::InvalidParam {
                name: "events".to_string(),
                value: events.len() as f64,
                reason: "walk-forward optimization requires at least 2 events".to_string(),
            });
        }

        let split = ((events.len() as f64) * self.config.train_ratio)
            .round()
            .clamp(1.0, (events.len() - 1) as f64) as usize;
        let train_events = &events[..split];
        let val_events = &events[split..];
        let engine = BacktestEngine::new(self.config.backtest.clone());
        let grid = Self::expand_grid(axes);
        let penalty = self.config.overfitting_penalty;

        let mut ranked: Vec<OptimizationCandidate> = grid
            .into_par_iter()
            .map(|params| {
                let mut train_strat = factory(params.clone())?;
                let train_report = engine.run(train_strat.as_mut(), train_events)?;
                let mut val_strat = factory(params.clone())?;
                let val_report = engine.run(val_strat.as_mut(), val_events)?;

                let overfitting_gap =
                    (train_report.metrics.sharpe_ratio - val_report.metrics.sharpe_ratio).max(0.0);
                let score = val_report.metrics.sharpe_ratio
                    + 0.01 * val_report.metrics.total_pnl_usd
                    - penalty * overfitting_gap;

                Ok(OptimizationCandidate {
                    params,
                    train_metrics: train_report.metrics,
                    validation_metrics: val_report.metrics,
                    overfitting_gap,
                    score,
                })
            })
            .collect::<Result<Vec<_>, CoreError>>()?;

        ranked.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| {
                    b.validation_metrics
                        .total_pnl_usd
                        .partial_cmp(&a.validation_metrics.total_pnl_usd)
                        .unwrap_or(Ordering::Equal)
                })
                .then_with(|| {
                    let ak = serde_json::to_string(a.params.as_map()).unwrap_or_default();
                    let bk = serde_json::to_string(b.params.as_map()).unwrap_or_default();
                    ak.cmp(&bk)
                })
        });

        Ok(OptimizationReport {
            train_events: train_events.len(),
            validation_events: val_events.len(),
            candidates_evaluated: ranked.len(),
            ranked,
        })
    }
}
