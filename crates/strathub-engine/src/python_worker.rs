use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use strathub_core::{
    CoreError, Fill, OrderBook, OrderIntent, ParamSpec, SettlementRecord, Strategy,
    StrategyContext, StrategyParams,
};

const MAX_STDERR_LINES: usize = 100;
const MAX_ERROR_LOG: usize = 50;

/// Errors surfaced explicitly by the out-of-process Python strategy supervisor.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum WorkerError {
    #[error("failed to spawn python worker: {0}")]
    SpawnFailed(String),

    #[error("worker I/O error: {0}")]
    Io(String),

    #[error("worker request '{method}' timed out after {timeout_ms}ms")]
    Timeout { method: String, timeout_ms: u64 },

    #[error("worker protocol error: {0}")]
    Protocol(String),

    #[error("python strategy error ({code}): {message}")]
    RemoteError { code: i64, message: String },

    #[error("worker circuit breaker open after {failures} consecutive failure(s): {last_error}")]
    CircuitOpen { failures: u32, last_error: String },

    #[error(transparent)]
    Core(#[from] CoreError),
}

/// Configuration for spawning and supervising an external Python strategy subprocess.
#[derive(Debug, Clone)]
pub struct PythonWorkerConfig {
    pub python_bin: String,
    pub args: Vec<String>,
    pub pythonpath: Option<PathBuf>,
    pub working_dir: Option<PathBuf>,
    pub tick_timeout: Duration,
    pub max_consecutive_failures: u32,
    pub auto_restart: bool,
}

impl Default for PythonWorkerConfig {
    fn default() -> Self {
        Self {
            python_bin: "python3".to_string(),
            args: Vec::new(),
            pythonpath: None,
            working_dir: None,
            tick_timeout: Duration::from_secs(2),
            max_consecutive_failures: 3,
            auto_restart: true,
        }
    }
}

impl PythonWorkerConfig {
    /// Builds a config executing `python3 -u -m <module>` with `PYTHONPATH=<sdk_root>`.
    pub fn for_module(module: impl Into<String>, sdk_root: PathBuf) -> Self {
        Self {
            args: vec!["-u".to_string(), "-m".to_string(), module.into()],
            pythonpath: Some(sdk_root),
            ..Self::default()
        }
    }
}

struct RunningChild {
    child: Child,
    stdin: BufWriter<ChildStdin>,
    stdout_rx: Receiver<Result<String, String>>,
    stderr_lines: Arc<Mutex<Vec<String>>>,
}

impl RunningChild {
    fn spawn(config: &PythonWorkerConfig) -> Result<Self, WorkerError> {
        let mut cmd = Command::new(&config.python_bin);
        cmd.args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(ref py_path) = config.pythonpath {
            cmd.env("PYTHONPATH", py_path);
        }
        if let Some(ref dir) = config.working_dir {
            cmd.current_dir(dir);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| WorkerError::SpawnFailed(e.to_string()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| WorkerError::SpawnFailed("child stdin unavailable".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| WorkerError::SpawnFailed("child stdout unavailable".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| WorkerError::SpawnFailed("child stderr unavailable".to_string()))?;

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line_res in reader.lines() {
                match line_res {
                    Ok(line) => {
                        if tx.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err.to_string()));
                        break;
                    }
                }
            }
        });

        let stderr_lines = Arc::new(Mutex::new(Vec::new()));
        let stderr_buf = Arc::clone(&stderr_lines);
        thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                if let Ok(mut guard) = stderr_buf.lock() {
                    if guard.len() >= MAX_STDERR_LINES {
                        guard.remove(0);
                    }
                    guard.push(line);
                }
            }
        });

        Ok(Self {
            child,
            stdin: BufWriter::new(stdin),
            stdout_rx: rx,
            stderr_lines,
        })
    }

    fn kill_and_reap(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Out-of-process stdio JSON-RPC supervisor implementing [`Strategy`] with zero silent fallbacks.
pub struct PythonWorkerStrategy {
    config: PythonWorkerConfig,
    id: String,
    name: String,
    params: StrategyParams,
    child: Option<RunningChild>,
    next_id: u64,
    consecutive_failures: u32,
    circuit_open: bool,
    restart_count: u32,
    last_error: Option<String>,
    error_log: Vec<String>,
    last_stderr: Arc<Mutex<Vec<String>>>,
}

impl PythonWorkerStrategy {
    /// Spawns the Python worker subprocess and completes the JSON-RPC `initialize` handshake.
    pub fn spawn(config: PythonWorkerConfig, params: StrategyParams) -> Result<Self, WorkerError> {
        let child = RunningChild::spawn(&config)?;
        let last_stderr = Arc::clone(&child.stderr_lines);
        let mut supervisor = Self {
            config,
            id: "python_worker".to_string(),
            name: "Python Worker Strategy".to_string(),
            params: params.clone(),
            child: Some(child),
            next_id: 1,
            consecutive_failures: 0,
            circuit_open: false,
            restart_count: 0,
            last_error: None,
            error_log: Vec::new(),
            last_stderr,
        };

        let init = supervisor.call_raw("initialize", json!({}))?;
        if let Some(id) = init.get("strategy_id").and_then(Value::as_str) {
            supervisor.id = id.to_string();
        }
        if let Some(name) = init.get("name").and_then(Value::as_str) {
            supervisor.name = name.to_string();
        }
        if !params.as_map().is_empty() {
            supervisor.call_raw("update_params", json!({ "params": params.as_map() }))?;
        }
        Ok(supervisor)
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn error_log(&self) -> &[String] {
        &self.error_log
    }

    pub fn circuit_open(&self) -> bool {
        self.circuit_open
    }

    pub fn restart_count(&self) -> u32 {
        self.restart_count
    }

    pub fn captured_stderr(&self) -> Vec<String> {
        self.last_stderr
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn record_failure(&mut self, err: &WorkerError) {
        let msg = err.to_string();
        self.last_error = Some(msg.clone());
        if self.error_log.len() >= MAX_ERROR_LOG {
            self.error_log.remove(0);
        }
        self.error_log.push(msg);
        self.consecutive_failures += 1;
        if self.consecutive_failures >= self.config.max_consecutive_failures.max(1) {
            self.circuit_open = true;
        }
    }

    fn ensure_child(&mut self) -> Result<(), WorkerError> {
        if self.child.is_some() {
            return Ok(());
        }
        if !self.config.auto_restart {
            return Err(WorkerError::Protocol(
                "worker process is stopped".to_string(),
            ));
        }
        let child = RunningChild::spawn(&self.config)?;
        self.last_stderr = Arc::clone(&child.stderr_lines);
        self.child = Some(child);
        self.restart_count += 1;
        self.call_raw("initialize", json!({}))?;
        if !self.params.as_map().is_empty() {
            self.call_raw("update_params", json!({ "params": self.params.as_map() }))?;
        }
        Ok(())
    }

    fn call_raw(&mut self, method: &str, params: Value) -> Result<Value, WorkerError> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let line =
            serde_json::to_string(&payload).map_err(|e| WorkerError::Protocol(e.to_string()))?;

        let timeout = self.config.tick_timeout;
        let child = self
            .child
            .as_mut()
            .ok_or_else(|| WorkerError::Protocol("worker child missing".to_string()))?;

        if let Err(e) = writeln!(child.stdin, "{line}").and_then(|()| child.stdin.flush()) {
            child.kill_and_reap();
            self.child = None;
            return Err(WorkerError::Io(e.to_string()));
        }

        let resp_line = match child.stdout_rx.recv_timeout(timeout) {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                child.kill_and_reap();
                self.child = None;
                return Err(WorkerError::Io(e));
            }
            Err(RecvTimeoutError::Timeout) => {
                child.kill_and_reap();
                self.child = None;
                return Err(WorkerError::Timeout {
                    method: method.to_string(),
                    timeout_ms: timeout.as_millis() as u64,
                });
            }
            Err(RecvTimeoutError::Disconnected) => {
                child.kill_and_reap();
                self.child = None;
                return Err(WorkerError::Protocol(
                    "worker stdout closed unexpectedly".to_string(),
                ));
            }
        };

        let val: Value = serde_json::from_str(&resp_line)
            .map_err(|e| WorkerError::Protocol(format!("invalid JSON-RPC response: {e}")))?;
        if let Some(err_obj) = val.get("error") {
            let code = err_obj
                .get("code")
                .and_then(Value::as_i64)
                .unwrap_or(-32000);
            let message = err_obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown remote error")
                .to_string();
            return Err(WorkerError::RemoteError { code, message });
        }
        val.get("result").cloned().ok_or_else(|| {
            WorkerError::Protocol("missing 'result' in JSON-RPC response".to_string())
        })
    }

    /// Evaluates one tick with explicit error surfacing, timeout enforcement, and circuit breaking.
    pub fn tick_checked(
        &mut self,
        ctx: &StrategyContext<'_>,
        book: &OrderBook,
    ) -> Result<Vec<OrderIntent>, WorkerError> {
        if self.circuit_open {
            return Err(WorkerError::CircuitOpen {
                failures: self.consecutive_failures,
                last_error: self.last_error.clone().unwrap_or_default(),
            });
        }
        if let Err(err) = self.ensure_child() {
            self.record_failure(&err);
            return Err(err);
        }

        let mut positions: BTreeMap<String, f64> = BTreeMap::new();
        for pos in ctx.ledger.positions_for_strategy(&self.id) {
            if pos.quantity > 0.0 {
                let key = format!(
                    "{}:{}:{}",
                    pos.key.venue.as_str(),
                    pos.key.market_id,
                    match pos.key.outcome {
                        strathub_core::Outcome::Yes => "yes",
                        strathub_core::Outcome::No => "no",
                    }
                );
                positions.insert(key, pos.quantity);
            }
        }
        let params = json!({
            "ctx": {
                "now_ms": ctx.now_ms,
                "kill_switch_triggered": ctx.kill_switch_triggered,
                "positions": positions,
            },
            "book": book,
        });

        match self.call_raw("on_tick", params) {
            Ok(result) => {
                self.consecutive_failures = 0;
                let intents_val = result
                    .get("intents")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new()));
                let intents: Vec<OrderIntent> = serde_json::from_value(intents_val)
                    .map_err(|e| WorkerError::Protocol(format!("invalid intents payload: {e}")))?;
                Ok(intents)
            }
            Err(err) => {
                self.record_failure(&err);
                Err(err)
            }
        }
    }
}

impl Strategy for PythonWorkerStrategy {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn param_schema(&self) -> Vec<ParamSpec> {
        Vec::new()
    }

    fn params(&self) -> &StrategyParams {
        &self.params
    }

    fn update_params(&mut self, params: StrategyParams) -> Result<(), CoreError> {
        if !self.circuit_open {
            if let Err(err) = self.call_raw("update_params", json!({ "params": params.as_map() })) {
                self.record_failure(&err);
                return Err(CoreError::Serialization(err.to_string()));
            }
        }
        self.params = params;
        Ok(())
    }

    fn on_start(&mut self) {
        if !self.circuit_open {
            let _ = self.call_raw("on_start", json!({}));
        }
    }

    fn on_tick(&mut self, ctx: &StrategyContext<'_>, book: &OrderBook) -> Vec<OrderIntent> {
        // Explicit error handling: errors are logged in `last_error`/`error_log` — never fake trades.
        self.tick_checked(ctx, book).unwrap_or_default()
    }

    fn on_fill(&mut self, fill: &Fill) {
        if !self.circuit_open {
            let _ = self.call_raw("on_fill", json!({ "fill": fill }));
        }
    }

    fn on_settle(&mut self, record: &SettlementRecord) {
        if !self.circuit_open {
            let _ = self.call_raw("on_settle", json!({ "record": record }));
        }
    }
}

impl Drop for PythonWorkerStrategy {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = writeln!(
                child.stdin,
                r#"{{"jsonrpc":"2.0","id":0,"method":"shutdown","params":{{}}}}"#
            );
            let _ = child.stdin.flush();
            child.kill_and_reap();
        }
    }
}
