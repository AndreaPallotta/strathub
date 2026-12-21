use crate::EngineHandle;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use strathub_core::StrategyParams;
use tokio::sync::{mpsc, oneshot};

/// Paper dashboard commands that must be ordered against market inputs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShadowControl {
    Toggle {
        id: String,
        enabled: bool,
    },
    ObserveOnly {
        id: String,
        observe_only: bool,
    },
    Params {
        id: String,
        params: StrategyParams,
    },
    Running {
        running: bool,
    },
    KillSwitch {
        halted: bool,
        reason: Option<String>,
    },
}

pub struct ShadowControlRequest {
    pub control: ShadowControl,
    pub reply: oneshot::Sender<Result<Value, String>>,
}

impl EngineHandle {
    pub(crate) async fn dispatch_control(&self, control: ShadowControl) -> Result<Value, String> {
        if let Some(sender) = &self.shadow_controls {
            let (reply, response) = oneshot::channel();
            sender
                .send(ShadowControlRequest { control, reply })
                .await
                .map_err(|_| "paper session is no longer accepting controls")?;
            return response
                .await
                .map_err(|_| "paper session did not acknowledge the control")?;
        }
        self.apply_shadow_control(control, chrono::Utc::now().timestamp_millis())
    }

    /// Applies a command at its recorded receipt time during live processing or replay.
    pub fn apply_shadow_control(
        &self,
        control: ShadowControl,
        timestamp_ms: i64,
    ) -> Result<Value, String> {
        Ok(match control {
            ShadowControl::Toggle { id, enabled } => json!(self.toggle_strategy(&id, enabled)?),
            ShadowControl::ObserveOnly { id, observe_only } => {
                json!(self.set_strategy_observe_only_at(&id, observe_only, timestamp_ms)?)
            }
            ShadowControl::Params { id, params } => {
                json!(self.update_strategy_params(&id, params)?)
            }
            ShadowControl::Running { running } => {
                self.set_running(running);
                json!({ "running": running, "mode": "paper" })
            }
            ShadowControl::KillSwitch {
                halted: true,
                reason,
            } => {
                let reason = reason.unwrap_or_else(|| "manual emergency kill switch".to_string());
                self.trigger_kill_switch(reason.clone());
                json!({ "kill_switch_halted": true, "reason": reason })
            }
            ShadowControl::KillSwitch { halted: false, .. } => {
                self.reset_kill_switch();
                json!({ "kill_switch_halted": false, "reason": null })
            }
        })
    }

    /// Creates a dashboard handle that forwards state changes to the session journal.
    pub fn with_shadow_controls(mut self, sender: mpsc::Sender<ShadowControlRequest>) -> Self {
        self.shadow_controls = Some(sender);
        self
    }
}
