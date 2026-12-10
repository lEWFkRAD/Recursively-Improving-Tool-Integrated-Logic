//! Chronoception — a sense of real elapsed wall-clock time between turns.
//!
//! Stateless language models have no internal clock: without a temporal cue they
//! act on stale state as if zero seconds passed. Chronoception supplies a compact
//! local timestamp + elapsed delta (`<turn-clock>`) and a one-shot dormancy notice
//! after long idle gaps, seeded from `sessions.db` so daemon restarts and machine
//! sleeps never reset the clock.

use std::collections::HashMap;
use std::sync::Mutex;

use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};

use super::{humanize_duration, wrap_fenced_block};

const FENCE_OPEN: &str = "<turn-clock>";
const FENCE_CLOSE: &str = "</turn-clock>";
const RUNTIME_NOTE: &str = "[Runtime timing for your own reasoning, not the user's words. Judge staleness with it; do not narrate it.]";
const MAX_SESSIONS: usize = 2048;

fn default_true() -> bool {
    true
}

fn default_gap_report_seconds() -> u64 {
    1800
}

fn default_chrono_max_chars() -> usize {
    400
}

/// Configuration for Modesty's chronoception (elapsed-time) sense.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChronoceptionConfig {
    /// Master switch. Enabled by default so Modesty is never time-blind.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Emit a compact local timestamp + delta on every turn.
    /// Set `false` to emit ONLY on long idle gaps (`>= gap_report_seconds`).
    #[serde(default = "default_true")]
    pub clock: bool,
    /// Real wall-clock idle threshold (seconds) for emitting a one-shot dormancy notice.
    #[serde(default = "default_gap_report_seconds")]
    pub gap_report_seconds: u64,
    /// Hard character cap on the `<turn-clock>` block (minimum 200).
    #[serde(default = "default_chrono_max_chars")]
    pub max_chars: usize,
    /// Pin each turn's `<turn-clock>` at its user-message index in `FrozenSessionPrompt`
    /// so the prompt stays strictly append-only across turns (100% KV prefix cache reuse,
    /// while `sessions.db` stays clean of synthetic tags).
    #[serde(default = "default_true")]
    pub pin_in_prefix: bool,
}

impl Default for ChronoceptionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            clock: true,
            gap_report_seconds: default_gap_report_seconds(),
            max_chars: default_chrono_max_chars(),
            pin_in_prefix: true,
        }
    }
}

#[derive(Debug, Default)]
struct ClockStore {
    seq: u64,
    /// session_id -> (last_access_seq, last_turn_wall_unix_secs)
    entries: HashMap<String, (u64, f64)>,
}

/// Thread-safe per-session wall-clock tracker.
pub struct ChronoceptionEngine {
    store: Mutex<ClockStore>,
}

impl Default for ChronoceptionEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ChronoceptionEngine {
    pub fn new() -> Self {
        Self {
            store: Mutex::new(ClockStore::default()),
        }
    }

    /// Return the previous wall-clock timestamp for `session_id` (falling back to
    /// `persisted_prev_wall` from `sessions.db` on cold start) and record `wall_now`.
    fn advance_wall(
        &self,
        session_id: &str,
        wall_now: f64,
        persisted_prev_wall: Option<f64>,
    ) -> Option<f64> {
        let key = if session_id.trim().is_empty() {
            "default-session"
        } else {
            session_id
        };
        let mut g = self.store.lock().unwrap_or_else(|e| e.into_inner());
        g.seq = g.seq.wrapping_add(1);
        let seq = g.seq;
        let prev = g
            .entries
            .get(key)
            .map(|(_, wall)| *wall)
            .or(persisted_prev_wall);
        g.entries.insert(key.to_string(), (seq, wall_now));
        if g.entries.len() > MAX_SESSIONS {
            if let Some(oldest_key) = g
                .entries
                .iter()
                .min_by_key(|(_, (s, _))| *s)
                .map(|(k, _)| k.clone())
            {
                g.entries.remove(&oldest_key);
            }
        }
        prev
    }

    /// Peek at the last recorded wall-clock timestamp for `session_id` without advancing it.
    pub fn last_wall_for_session(&self, session_id: &str) -> Option<f64> {
        let g = self.store.lock().unwrap_or_else(|e| e.into_inner());
        g.entries.get(session_id).map(|(_, wall)| *wall)
    }

    /// Format a Unix timestamp bucketed to the current minute in local time (`YYYY-MM-DD HH:MM TZ`).
    /// Minute-bucketing keeps rapid-fire turns within a minute byte-identical for cache stability.
    fn format_local_minute(wall_now: f64) -> String {
        let bucket_secs = ((wall_now.max(0.0) as i64) / 60) * 60;
        match Local.timestamp_opt(bucket_secs, 0).single() {
            Some(dt) => dt.format("%Y-%m-%d %H:%M %Z").to_string(),
            None => chrono::DateTime::from_timestamp(bucket_secs, 0)
                .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_else(|| "unknown-time".to_string()),
        }
    }

    /// Build the `<turn-clock>` block for this turn, or `None` to stay silent.
    pub fn build_turn_clock(
        &self,
        session_id: &str,
        wall_now: f64,
        persisted_prev_wall: Option<f64>,
        cfg: &ChronoceptionConfig,
    ) -> Option<String> {
        if !cfg.enabled {
            return None;
        }
        let ts = Self::format_local_minute(wall_now);
        self.build_turn_clock_with_ts(session_id, wall_now, &ts, persisted_prev_wall, cfg)
    }

    /// Deterministic testable variant taking an explicit formatted timestamp string.
    pub fn build_turn_clock_with_ts(
        &self,
        session_id: &str,
        wall_now: f64,
        formatted_ts: &str,
        persisted_prev_wall: Option<f64>,
        cfg: &ChronoceptionConfig,
    ) -> Option<String> {
        if !cfg.enabled {
            return None;
        }
        let prev = self.advance_wall(session_id, wall_now, persisted_prev_wall);
        // Ignore backward clock jumps (NTP/skew) — only positive deltas carry real elapsed time.
        let delta = prev.and_then(|p| {
            let d = wall_now - p;
            if d.is_finite() && d > 0.0 {
                Some(d)
            } else {
                None
            }
        });

        let mut parts: Vec<String> = Vec::new();
        if cfg.clock {
            if let Some(d) = delta {
                parts.push(format!(
                    "clock {formatted_ts}, +{} since your last turn.",
                    humanize_duration(d)
                ));
            } else {
                parts.push(format!("clock {formatted_ts} (first turn this session)."));
            }
        }

        if let Some(d) = delta {
            if d >= cfg.gap_report_seconds as f64 {
                if cfg.clock {
                    parts.push(
                        "You were idle that long; time-sensitive state (files, jobs, health, the clock) may have moved on."
                            .to_string(),
                    );
                } else {
                    parts.push(format!(
                        "~{} idle since your last turn; time-sensitive state (files, jobs, health, the clock) may have moved on.",
                        humanize_duration(d)
                    ));
                }
            }
        }

        if parts.is_empty() {
            return None;
        }

        let max_chars = cfg.max_chars.max(200);
        Some(wrap_fenced_block(
            FENCE_OPEN,
            RUNTIME_NOTE,
            &parts.join(" "),
            FENCE_CLOSE,
            max_chars,
        ))
    }
}
