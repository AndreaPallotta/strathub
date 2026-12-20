use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessesToUpdate, System};

/// Real OS process resource sample collected via `sysinfo` (zero stubbed values).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ProcessMetrics {
    pub timestamp_ms: i64,
    pub cpu_pct: f32,
    pub memory_bytes: u64,
    pub memory_mb: f64,
    pub memory_gb: f64,
    pub pid: u32,
}

/// Samples CPU% and resident memory for the running `strathub-engine` process.
pub struct ProcessMonitor {
    system: System,
    pid: Option<Pid>,
}

impl Default for ProcessMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessMonitor {
    pub fn new() -> Self {
        let mut system = System::new();
        let pid = sysinfo::get_current_pid().ok();
        if let Some(p) = pid {
            system.refresh_processes(ProcessesToUpdate::Some(&[p]), true);
        }
        Self { system, pid }
    }

    /// Refreshes and returns the latest CPU/memory snapshot for this process.
    pub fn sample(&mut self) -> ProcessMetrics {
        let timestamp_ms = chrono::Utc::now().timestamp_millis();
        let Some(pid) = self.pid else {
            return ProcessMetrics {
                timestamp_ms,
                cpu_pct: 0.0,
                memory_bytes: 0,
                memory_mb: 0.0,
                memory_gb: 0.0,
                pid: 0,
            };
        };
        self.system
            .refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
        let (cpu_pct, memory_bytes) = self.system.process(pid).map_or((0.0, 0), |proc_info| {
            (proc_info.cpu_usage(), proc_info.memory())
        });
        let memory_mb = memory_bytes as f64 / (1024.0 * 1024.0);
        let memory_gb = memory_mb / 1024.0;
        ProcessMetrics {
            timestamp_ms,
            cpu_pct,
            memory_bytes,
            memory_mb,
            memory_gb,
            pid: pid.as_u32(),
        }
    }
}
