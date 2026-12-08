//! Sentinel cases persistence repository over [`SessionStore`].

use anyhow::Result;
use chrono::Utc;
use rusqlite::params;
use uuid::Uuid;

use modesty_effects::sha256_hex;

use crate::desk::{NewSentinelCase, SentinelCase};

use super::SessionStore;

impl SessionStore {
    pub async fn upsert_sentinel_case(
        &self,
        input: NewSentinelCase,
    ) -> Result<(SentinelCase, bool)> {
        self.with_conn(move |conn| {
            let now = Utc::now();
            let now_str = now.to_rfc3339();
            let source = if input.source.trim().is_empty() {
                "code".to_string()
            } else {
                input.source.trim().to_ascii_lowercase()
            };
            let severity = input
                .severity
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("warn")
                .to_ascii_lowercase();
            let issue_hash = input
                .issue_hash
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    let basis = format!(
                        "{}|{}|{}",
                        source,
                        input.title.trim(),
                        input.repo_path.as_deref().unwrap_or("")
                    );
                    sha256_hex(basis.as_bytes())[..16].to_string()
                });

            // Deduplicate by issue_hash:
            // 1) If an open case already exists for this issue_hash, always update it in place
            //    (never spawn duplicate open rows every 15 minutes).
            // 2) For recently resolved/dismissed cases, honor a 15-minute cooldown before reopening.
            let existing: Option<SentinelCase> = conn
                .query_row(
                    "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                     FROM sentinel_cases WHERE issue_hash = ?1 ORDER BY CASE WHEN status = 'open' THEN 0 ELSE 1 END, updated_at DESC LIMIT 1",
                    params![&issue_hash],
                    Self::row_to_sentinel_case,
                )
                .ok();

            if let Some(prev) = existing {
                let within_cooldown = chrono::DateTime::parse_from_rfc3339(&prev.updated_at)
                    .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds() < 900)
                    .unwrap_or(false);
                if prev.status == "open" {
                    let next_summary = if input.summary.trim().is_empty() {
                        prev.summary.clone()
                    } else {
                        input.summary.clone()
                    };
                    let next_proof = if input.proof.trim().is_empty() {
                        prev.proof.clone()
                    } else {
                        input.proof.clone()
                    };
                    let next_diff = input.diff.or(prev.diff.clone());
                    let next_rec = input.melange_recording.or(prev.melange_recording.clone());
                    conn.execute(
                        "UPDATE sentinel_cases SET summary = ?1, proof = ?2, diff = ?3, melange_recording = ?4, updated_at = ?5 WHERE id = ?6",
                        params![next_summary, next_proof, next_diff, next_rec, now_str, prev.id],
                    )?;
                    let updated = conn.query_row(
                        "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                         FROM sentinel_cases WHERE id = ?1",
                        params![prev.id],
                        Self::row_to_sentinel_case,
                    )?;
                    return Ok((updated, false));
                }
                if within_cooldown {
                    return Ok((prev, false));
                }
            }

            let case = SentinelCase {
                id: Uuid::new_v4().to_string(),
                issue_hash,
                source,
                title: input.title,
                summary: input.summary,
                proof: input.proof,
                repo_path: input.repo_path,
                diff: input.diff,
                melange_recording: input.melange_recording,
                severity,
                status: "open".to_string(),
                created_at: now_str.clone(),
                updated_at: now_str,
                resolution_note: None,
            };
            conn.execute(
                "INSERT INTO sentinel_cases (id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    case.id,
                    case.issue_hash,
                    case.source,
                    case.title,
                    case.summary,
                    case.proof,
                    case.repo_path,
                    case.diff,
                    case.melange_recording,
                    case.severity,
                    case.status,
                    case.created_at,
                    case.updated_at,
                    case.resolution_note,
                ],
            )?;
            Ok((case, true))
        })
        .await
    }

    pub async fn list_sentinel_cases(
        &self,
        status_filter: Option<&str>,
    ) -> Result<Vec<SentinelCase>> {
        let status_filter = status_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        self.with_conn(move |conn| {
            let mut out = Vec::new();
            if let Some(status) = status_filter {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                     FROM sentinel_cases WHERE status = ?1 ORDER BY updated_at DESC LIMIT 100",
                )?;
                let rows = stmt.query_map(params![status], Self::row_to_sentinel_case)?;
                for r in rows {
                    out.push(r?);
                }
            } else {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                     FROM sentinel_cases ORDER BY CASE WHEN status = 'open' THEN 0 ELSE 1 END, updated_at DESC LIMIT 100",
                )?;
                let rows = stmt.query_map([], Self::row_to_sentinel_case)?;
                for r in rows {
                    out.push(r?);
                }
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_sentinel_case(&self, id: &str) -> Result<Option<SentinelCase>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let res = conn.query_row(
                "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                 FROM sentinel_cases WHERE id = ?1",
                params![id],
                Self::row_to_sentinel_case,
            );
            match res {
                Ok(c) => Ok(Some(c)),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
        .await
    }

    pub async fn update_sentinel_case_status(
        &self,
        id: &str,
        status: &str,
        resolution_note: Option<&str>,
    ) -> Result<Option<SentinelCase>> {
        let id = id.to_string();
        let status = status.to_string();
        let resolution_note = resolution_note.map(ToString::to_string);
        let now_str = Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            let n = conn.execute(
                "UPDATE sentinel_cases SET status = ?1, resolution_note = ?2, updated_at = ?3 WHERE id = ?4",
                params![status, resolution_note, now_str, id],
            )?;
            if n == 0 {
                return Ok(None);
            }
            let updated = conn.query_row(
                "SELECT id, issue_hash, source, title, summary, proof, repo_path, diff, melange_recording, severity, status, created_at, updated_at, resolution_note
                 FROM sentinel_cases WHERE id = ?1",
                params![id],
                Self::row_to_sentinel_case,
            )?;
            Ok(Some(updated))
        })
        .await
    }

    fn row_to_sentinel_case(r: &rusqlite::Row<'_>) -> rusqlite::Result<SentinelCase> {
        Ok(SentinelCase {
            id: r.get(0)?,
            issue_hash: r.get(1)?,
            source: r.get(2)?,
            title: r.get(3)?,
            summary: r.get(4)?,
            proof: r.get(5)?,
            repo_path: r.get(6)?,
            diff: r.get(7)?,
            melange_recording: r.get(8)?,
            severity: r.get(9)?,
            status: r.get(10)?,
            created_at: r.get(11)?,
            updated_at: r.get(12)?,
            resolution_note: r.get(13)?,
        })
    }
}
