//! Chronoception (elapsed-time awareness) and Proprioception (host/body-state sense)
//! for Modesty.
//!
//! Design invariants:
//! - **Chronoception** gives the stateless model real wall-clock time and elapsed delta
//!   between turns (`<turn-clock>`), seeded from `sessions.db` across daemon restarts,
//!   and prefix-pinned onto each turn's user message so Barbatos/cloud KV prefix caches
//!   stay append-only and hot.
//! - **Proprioception** delivers rare, ephemeral delta heartbeats (`<host-telemetry>`)
//!   only when host/engine/hardware/context state materially shifts (silence on all-green
//!   baseline), plus an on-demand `body_state` tool for live full readings, plus a scoped
//!   output honesty firewall that prevents first-person machine-state narration leaks on
//!   signalled turns.
//! - **Fail-closed & low-latency**: sensor failures are data, never exceptions into the
//!   turn loop; snapshot collection uses stale-while-revalidate outside locks.

pub mod chronoception;
pub mod firewall;
pub mod proprioception;
pub mod telemetry;

#[cfg(test)]
mod tests;

pub use chronoception::{ChronoceptionConfig, ChronoceptionEngine};
pub use firewall::scrub as scrub_leaked_self_narration;
pub use proprioception::{
    BodySnapshot, DashboardRollup, HeartbeatMode, ProprioceptionConfig, ProprioceptionEngine,
    RuntimeBodyState,
};
pub use telemetry::{
    DiskReading, GpuReading, LoadReading, MemoryReading, NativeHardwareSnapshot, NetworkReading,
};

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Result of running the turn-prologue sense checks before an LLM call.
#[derive(Debug, Clone, Default)]
pub struct TurnSensePrologue {
    /// `<turn-clock>` block for this turn (if chronoception emitted one).
    pub chrono_block: Option<String>,
    /// Whether `chrono_block` should be prefix-pinned at the turn's user message index
    /// (append-only, KV-cache neutral) rather than ephemeral.
    pub pin_chrono: bool,
    /// Ephemeral `<host-telemetry>` block for the current turn only (never persisted or pinned).
    pub proprio_block: Option<String>,
    /// True when a proprioception self-signal actually fired this turn — activates the
    /// scoped output honesty firewall for this turn's final assistant reply.
    pub proprio_signal_fired: bool,
}

/// Process-wide sense hub owned by `ModestyRuntime`.
pub struct SenseHub {
    pub chrono: ChronoceptionEngine,
    pub proprio: ProprioceptionEngine,
    pub chrono_cfg: std::sync::RwLock<ChronoceptionConfig>,
    pub proprio_cfg: std::sync::RwLock<ProprioceptionConfig>,
}

impl SenseHub {
    pub fn new(chrono_cfg: ChronoceptionConfig, proprio_cfg: ProprioceptionConfig) -> Arc<Self> {
        Arc::new(Self {
            chrono: ChronoceptionEngine::new(),
            proprio: ProprioceptionEngine::new(),
            chrono_cfg: std::sync::RwLock::new(chrono_cfg),
            proprio_cfg: std::sync::RwLock::new(proprio_cfg),
        })
    }

    pub fn chrono_config(&self) -> ChronoceptionConfig {
        self.chrono_cfg
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn proprio_config(&self) -> ProprioceptionConfig {
        self.proprio_cfg
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_chrono_config(&self, cfg: ChronoceptionConfig) {
        *self.chrono_cfg.write().unwrap_or_else(|e| e.into_inner()) = cfg;
    }

    pub fn set_proprio_config(&self, cfg: ProprioceptionConfig) {
        *self.proprio_cfg.write().unwrap_or_else(|e| e.into_inner()) = cfg;
    }

    /// Current Unix wall-clock time in seconds.
    pub fn wall_now_secs() -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }

    /// Evaluate both senses for an upcoming user turn. Never fails the turn.
    pub async fn evaluate_turn_prologue(
        &self,
        session_id: &str,
        persisted_prev_wall: Option<f64>,
        cwd: &str,
        basalt_cached: Option<crate::events::BasaltStatus>,
        runtime_state: RuntimeBodyState,
        ctx_tokens: usize,
    ) -> TurnSensePrologue {
        let chrono_cfg = self.chrono_config();
        let proprio_cfg = self.proprio_config();
        let mut out = TurnSensePrologue::default();

        if chrono_cfg.enabled {
            let wall_now = Self::wall_now_secs();
            out.chrono_block =
                self.chrono
                    .build_turn_clock(session_id, wall_now, persisted_prev_wall, &chrono_cfg);
            out.pin_chrono = chrono_cfg.pin_in_prefix;
        }

        if proprio_cfg.enabled && proprio_cfg.heartbeat != HeartbeatMode::Off {
            let snap = self
                .proprio
                .get_snapshot(cwd, basalt_cached, runtime_state, &proprio_cfg, false)
                .await;
            if let Some(hb) =
                self.proprio
                    .build_heartbeat(session_id, &snap, ctx_tokens, &proprio_cfg)
            {
                out.proprio_block = Some(hb);
                out.proprio_signal_fired = true;
            }
        }

        out
    }
}

/// Format a human-friendly elapsed duration (`45s`, `12 min`, `2.5 h`, `3.1 days`).
pub fn humanize_duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "0s".to_string();
    }
    if seconds < 90.0 {
        return format!("{}s", seconds as u64);
    }
    let minutes = seconds / 60.0;
    if minutes < 90.0 {
        return format!("{:.0} min", minutes);
    }
    let hours = minutes / 60.0;
    if hours < 48.0 {
        return format!("{:.1} h", hours);
    }
    format!("{:.1} days", hours / 24.0)
}

/// Truncate a fenced block to `max_chars` while keeping open/close fences intact.
pub(crate) fn wrap_fenced_block(
    fence_open: &str,
    note: &str,
    body: &str,
    fence_close: &str,
    max_chars: usize,
) -> String {
    let full = format!("{fence_open}\n{note}\n\n{body}\n{fence_close}");
    if full.chars().count() <= max_chars {
        return full;
    }
    let overhead = fence_open.chars().count()
        + fence_close.chars().count()
        + note.chars().count()
        + 4; // newlines
    let budget = max_chars.saturating_sub(overhead).saturating_sub(1).max(20);
    let clipped: String = body.chars().take(budget).collect();
    format!("{fence_open}\n{note}\n\n{clipped}…\n{fence_close}")
}
