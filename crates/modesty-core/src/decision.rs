//! Fail-closed client for the local Jev-style Qwen4 Decision Adapter (`:8015`).
//!
//! All calls are strictly **fail-closed**:
//! - When `decision_adapter_url` is unset (or unreachable / times out / returns an
//!   error or `outcome.status == "abstain"`), callers receive `None` / `false` and
//!   fall back to Modesty's existing deterministic behavior.
//! - Interactive routing calls use a tight timeout (`2.5s`) and never block turns
//!   if the adapter is unavailable; background triage / RSI calls pass
//!   `priority: "background"` so Barbatos enforces GPU thermal guard and never
//!   preempts interactive chats.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::ModestyConfig;
use crate::desk::{NewSentinelCase, SpeculateLaneResult};

const INTERACTIVE_TIMEOUT: Duration = Duration::from_millis(2500);
const BACKGROUND_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionPriority {
    Interactive,
    Background,
}

impl DecisionPriority {
    fn as_str(self) -> &'static str {
        match self {
            DecisionPriority::Interactive => "interactive",
            DecisionPriority::Background => "background",
        }
    }

    fn timeout(self) -> Duration {
        match self {
            DecisionPriority::Interactive => INTERACTIVE_TIMEOUT,
            DecisionPriority::Background => BACKGROUND_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionCandidate {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub raw_score: Option<f64>,
    #[serde(default)]
    pub calibrated_confidence: Option<f64>,
    #[serde(default)]
    pub rejection_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionOutcome {
    pub status: String,
    #[serde(default)]
    pub winner_id: Option<String>,
    #[serde(default)]
    pub top_candidate_id: Option<String>,
    #[serde(default)]
    pub value: Option<f64>,
    #[serde(default)]
    pub abstain_reason: Option<String>,
    #[serde(default)]
    pub margin: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionRecord {
    pub decision_id: String,
    #[serde(default)]
    pub decision_type: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub raw_score_source: String,
    #[serde(default)]
    pub candidates: Vec<DecisionCandidate>,
    pub outcome: DecisionOutcome,
    #[serde(default)]
    pub latency_ms: f64,
}

impl DecisionRecord {
    /// Returns the winning candidate ID ONLY when the adapter reached a calibrated
    /// decision (`status == "decision"`). Never converts an abstention into a guess.
    pub fn decided_winner_id(&self) -> Option<&str> {
        if self.outcome.status == "decision" {
            self.outcome.winner_id.as_deref()
        } else {
            None
        }
    }

    /// Returns the numeric score value ONLY when `status == "decision"`.
    pub fn decided_value(&self) -> Option<f64> {
        if self.outcome.status == "decision" {
            self.outcome.value
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SentinelTriageVerdict {
    IgnoreNoise,
    MorningDeskBrief,
    UrgentAlert,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnRouteVerdict {
    FastDirect,
    NormalTir,
    DeepLoop,
}

#[derive(Clone)]
pub struct DecisionClient {
    base_url: Option<String>,
    http: reqwest::Client,
}

impl DecisionClient {
    pub fn new(config: &ModestyConfig) -> Self {
        let env_url = std::env::var("MODESTY_DECISION_ADAPTER_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let raw_url = env_url.or_else(|| {
            config
                .decision_adapter_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
        Self::from_base_url(raw_url)
    }

    pub fn from_base_url(base_url: Option<String>) -> Self {
        let normalized = base_url
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty());
        let http = reqwest::Client::builder()
            .no_proxy()
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            base_url: normalized,
            http,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.base_url.is_some()
    }

    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    async fn post_decide(
        &self,
        payload: serde_json::Value,
        priority: DecisionPriority,
    ) -> Option<DecisionRecord> {
        let base = self.base_url.as_deref()?;
        let url = format!("{base}/v1/decide");
        let resp = self
            .http
            .post(&url)
            .header("X-Barbatos-Priority", priority.as_str())
            .timeout(priority.timeout())
            .json(&payload)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json::<DecisionRecord>().await.ok()
    }

    pub async fn decide_choice(
        &self,
        decision_type: &str,
        prompt: &str,
        candidates: &[(&str, &str)],
        evidence_refs: &[String],
        priority: DecisionPriority,
    ) -> Option<DecisionRecord> {
        if !self.is_enabled() || candidates.len() < 2 {
            return None;
        }
        let cands: Vec<serde_json::Value> = candidates
            .iter()
            .map(|(id, label)| json!({ "id": id, "label": label }))
            .collect();
        let payload = json!({
            "decision_type": decision_type,
            "kind": "choice",
            "priority": priority.as_str(),
            "prompt": prompt,
            "candidates": cands,
            "evidence_refs": evidence_refs,
        });
        self.post_decide(payload, priority).await
    }

    pub async fn decide_yesno(
        &self,
        decision_type: &str,
        prompt: &str,
        evidence_refs: &[String],
        priority: DecisionPriority,
    ) -> Option<DecisionRecord> {
        if !self.is_enabled() {
            return None;
        }
        let payload = json!({
            "decision_type": decision_type,
            "kind": "yesno",
            "priority": priority.as_str(),
            "prompt": prompt,
            "evidence_refs": evidence_refs,
        });
        self.post_decide(payload, priority).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn decide_score(
        &self,
        decision_type: &str,
        prompt: &str,
        min: f64,
        max: f64,
        tolerance: Option<f64>,
        evidence_refs: &[String],
        priority: DecisionPriority,
    ) -> Option<DecisionRecord> {
        if !self.is_enabled() || !(min.is_finite() && max.is_finite() && min < max) {
            return None;
        }
        let mut payload = json!({
            "decision_type": decision_type,
            "kind": "score",
            "priority": priority.as_str(),
            "prompt": prompt,
            "range": { "min": min, "max": max },
            "evidence_refs": evidence_refs,
        });
        if let Some(tol) = tolerance {
            if tol.is_finite() && tol >= 0.0 {
                payload["tolerance"] = json!(tol);
            }
        }
        self.post_decide(payload, priority).await
    }

    // -----------------------------------------------------------------------
    // Consumer 1: Ambient Sentinel / Morning Desk triage
    // -----------------------------------------------------------------------

    /// Classify an incoming sentinel anomaly into `ignore_noise`, `morning_desk_brief`,
    /// or `urgent_alert`. Returns `None` on abstain or adapter unavailability.
    pub async fn triage_sentinel_case(
        &self,
        input: &NewSentinelCase,
    ) -> Option<(SentinelTriageVerdict, String)> {
        if !self.is_enabled() {
            return None;
        }
        let prompt = format!(
            "Classify this background sentinel finding from a local developer workstation.\n\
             Categories:\n\
             - urgent_alert: active crash, security/credential exposure, data loss risk, or broken live service needing immediate attention.\n\
             - morning_desk_brief: real bug, test failure, or patchable anomaly suitable for next-morning review.\n\
             - ignore_noise: benign transient warning, duplicate chatter, or non-actionable noise.\n\n\
             Source: {}\n\
             Reported severity: {}\n\
             Title: {}\n\
             Summary: {}\n\
             Proof: {}",
            trunc(&input.source, 64),
            input.severity.as_deref().unwrap_or("warn"),
            trunc(&input.title, 200),
            trunc(&input.summary, 600),
            trunc(&input.proof, 600),
        );
        let refs = vec![format!("modesty:sentinel:{}", trunc(&input.title, 64))];
        let rec = self
            .decide_choice(
                "modesty:sentinel-triage",
                &prompt,
                &[
                    ("A", "urgent_alert"),
                    ("B", "morning_desk_brief"),
                    ("C", "ignore_noise"),
                ],
                &refs,
                DecisionPriority::Background,
            )
            .await?;
        let verdict = match rec.decided_winner_id()? {
            "A" => SentinelTriageVerdict::UrgentAlert,
            "B" => SentinelTriageVerdict::MorningDeskBrief,
            "C" => SentinelTriageVerdict::IgnoreNoise,
            _ => return None,
        };
        Some((verdict, rec.decision_id))
    }

    // -----------------------------------------------------------------------
    // Consumer 2: RSI semantic user-correction & trajectory quality scoring
    // -----------------------------------------------------------------------

    /// Semantic backstop for `modesty_rsi::detect_user_correction`: checks whether a short
    /// user follow-up corrects, rejects, or reports an error in the previous assistant turn.
    /// Fails closed (`false`) on abstain or adapter unavailability.
    pub async fn detect_semantic_user_correction(
        &self,
        previous_assistant: &str,
        user_followup: &str,
        session_id: &str,
    ) -> bool {
        if !self.is_enabled() {
            return false;
        }
        let follow = user_followup.trim();
        if follow.is_empty() || follow.len() > 600 || follow.starts_with('/') {
            return false;
        }
        let prompt = format!(
            "Previous assistant reply (truncated):\n{}\n\n\
             User's immediate follow-up message:\n{}\n\n\
             Question: Is the user correcting, rejecting, or reporting a mistake/failure in the previous assistant reply? \
             Answer Yes only if the user says the previous reply was wrong, broke something, missed the requirement, or asks to undo/redo it. \
             Answer No if the user is asking a new follow-up question, moving to the next step, or expressing approval.",
            trunc(previous_assistant, 700),
            trunc(follow, 600),
        );
        let refs = vec![format!("modesty:rsi:session:{session_id}")];
        let Some(rec) = self
            .decide_yesno(
                "modesty:rsi-user-correction",
                &prompt,
                &refs,
                DecisionPriority::Background,
            )
            .await
        else {
            return false;
        };
        rec.decided_winner_id() == Some("yes")
    }

    /// Score a completed turn's overall execution quality on a 0..10 scale for RSI curation.
    pub async fn score_trajectory_quality(
        &self,
        user_prompt: &str,
        assistant_response: &str,
        outcome_status: &str,
        session_id: &str,
    ) -> Option<(f64, String)> {
        if !self.is_enabled() {
            return None;
        }
        let prompt = format!(
            "Rate the quality of this assistant turn from 0 (completely failed/harmful) to 10 (accurate, complete, concise).\n\
             Recorded outcome status: {outcome_status}\n\n\
             User request:\n{}\n\n\
             Assistant response:\n{}",
            trunc(user_prompt, 500),
            trunc(assistant_response, 900),
        );
        let refs = vec![format!("modesty:rsi:quality:{session_id}")];
        let rec = self
            .decide_score(
                "modesty:rsi-trajectory-quality",
                &prompt,
                0.0,
                10.0,
                Some(1.0),
                &refs,
                DecisionPriority::Background,
            )
            .await?;
        let val = rec.decided_value()?;
        Some((val, rec.decision_id))
    }

    // -----------------------------------------------------------------------
    // Consumer 3: Speculative K-Branch winner tie-breaker
    // -----------------------------------------------------------------------

    /// Choose the best candidate lane among closely-scored speculative branches.
    /// Returns the index into `tied_lanes` and the `decision_id` only on a confident decision.
    pub async fn break_speculate_tie(
        &self,
        task_prompt: &str,
        tied_lanes: &[&SpeculateLaneResult],
    ) -> Option<(usize, String)> {
        if !self.is_enabled() || tied_lanes.len() < 2 || tied_lanes.len() > 8 {
            return None;
        }
        const LETTERS: [&str; 8] = ["A", "B", "C", "D", "E", "F", "G", "H"];
        let mut body = format!(
            "Choose the single best candidate solution for the user's task. \
             Prefer correctness, completeness, clean minimal diffs, and verified evidence.\n\n\
             Task:\n{}\n\nCandidates:",
            trunc(task_prompt, 600),
        );
        let mut cands: Vec<(&str, &str)> = Vec::with_capacity(tied_lanes.len());
        let mut labels: Vec<String> = Vec::with_capacity(tied_lanes.len());
        for (idx, lane) in tied_lanes.iter().enumerate() {
            let letter = LETTERS[idx];
            labels.push(format!("lane_{} ({})", lane.lane, lane.label));
            body.push_str(&format!(
                "\n\n--- Candidate {} (lane {}, verified_pass={}, score={:.2}) ---\nResponse:\n{}",
                letter,
                lane.lane,
                lane.verified_pass,
                lane.score,
                trunc(&lane.content, 500),
            ));
            if let Some(ref diff) = lane.diff_preview {
                body.push_str(&format!("\nDiff preview:\n{}", trunc(diff, 400)));
            }
        }
        for (idx, lbl) in labels.iter().enumerate() {
            cands.push((LETTERS[idx], lbl.as_str()));
        }
        let refs = vec!["modesty:speculate:tie-break".to_string()];
        let rec = self
            .decide_choice(
                "modesty:speculate-winner",
                &body,
                &cands,
                &refs,
                DecisionPriority::Interactive,
            )
            .await?;
        let winner = rec.decided_winner_id()?;
        let pos = LETTERS.iter().position(|&l| l == winner)?;
        if pos < tied_lanes.len() {
            Some((pos, rec.decision_id))
        } else {
            None
        }
    }

    // -----------------------------------------------------------------------
    // Consumer 4: Fast-path vs Deep-loop Qwen4 turn router
    // -----------------------------------------------------------------------

    /// Route an interactive Qwen4 turn between `fast_direct` (`qwen4-35b-a3b-fast`,
    /// single-pass, no heavy thinking), `normal_tir`, and `deep_loop`.
    /// Callers MUST fail safe upward (keep default full model/thinking) on `None`/abstain.
    pub async fn route_turn(
        &self,
        user_prompt: &str,
        has_images: bool,
        history_len: usize,
        session_id: &str,
    ) -> Option<(TurnRouteVerdict, String)> {
        if !self.is_enabled() {
            return None;
        }
        let trimmed = user_prompt.trim();
        if trimmed.len() > 800 || (trimmed.is_empty() && !has_images) {
            // Long/dense prompts default straight to full reasoning without extra latency.
            return None;
        }
        let attachment_note = if has_images {
            "Attached media: user included image(s). Direct visual identification, description, OCR, or simple questions about the image belong in fast_direct; debugging code/logs or repo tasks from a screenshot belong in normal_tir.\n"
        } else {
            ""
        };
        let prompt = format!(
            "Route this user message to the right inference tier for a local coding & ops assistant.\n\
             Categories:\n\
             - fast_direct: trivial factual question, quick greeting, simple explanation, one-line conversion, or direct image inspection/description/OCR needing no repo inspection or multi-step reasoning.\n\
             - normal_tir: standard coding, debugging, file inspection, tool use, or multi-step task.\n\
             - deep_loop: complex architecture design, tricky math/proof, subtle concurrency/systems bug, or high-stakes review.\n\n\
             {attachment_note}\
             Conversation prior messages: {history_len}\n\
             User message:\n{}",
            if trimmed.is_empty() { "[image only]".to_string() } else { trunc(trimmed, 800) },
        );
        let refs = vec![format!("modesty:route:session:{session_id}")];
        let rec = self
            .decide_choice(
                "modesty:turn-route",
                &prompt,
                &[
                    ("A", "fast_direct"),
                    ("B", "normal_tir"),
                    ("C", "deep_loop"),
                ],
                &refs,
                DecisionPriority::Interactive,
            )
            .await?;
        let verdict = match rec.decided_winner_id()? {
            "A" => TurnRouteVerdict::FastDirect,
            "B" => TurnRouteVerdict::NormalTir,
            "C" => TurnRouteVerdict::DeepLoop,
            _ => return None,
        };
        Some((verdict, rec.decision_id))
    }
}

fn trunc(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(max_chars).collect();
        out.push_str(" [...]");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_adapter(
        response_json: serde_json::Value,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body = response_json.to_string();
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            req
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn disabled_client_returns_none_without_network() {
        let client = DecisionClient::from_base_url(None);
        assert!(!client.is_enabled());
        assert!(client
            .route_turn("what is 2+2?", false, 0, "s1")
            .await
            .is_none());
        assert!(
            !client
                .detect_semantic_user_correction("done", "actually that broke", "s1")
                .await
        );
    }

    #[tokio::test]
    async fn sentinel_triage_maps_decision_and_sends_background_priority() {
        let (url, handle) = spawn_mock_adapter(json!({
            "decision_id": "dec_sent_1",
            "decision_type": "modesty:sentinel-triage",
            "kind": "choice",
            "raw_score_source": "logprobs",
            "candidates": [],
            "outcome": { "status": "decision", "winner_id": "A", "top_candidate_id": "A" },
            "latency_ms": 42.0
        }))
        .await;
        let client = DecisionClient::from_base_url(Some(url));
        let case = NewSentinelCase {
            source: "ops".into(),
            title: "disk full on /var".into(),
            summary: "root partition at 99.8%".into(),
            ..Default::default()
        };
        let (verdict, id) = client.triage_sentinel_case(&case).await.unwrap();
        assert_eq!(verdict, SentinelTriageVerdict::UrgentAlert);
        assert_eq!(id, "dec_sent_1");
        let raw_req = handle.await.unwrap();
        assert!(raw_req
            .to_ascii_lowercase()
            .contains("x-barbatos-priority: background"));
    }

    #[tokio::test]
    async fn abstention_always_fails_closed_for_routing_and_rsi() {
        let (url, _handle) = spawn_mock_adapter(json!({
            "decision_id": "dec_abst_1",
            "outcome": {
                "status": "abstain",
                "winner_id": null,
                "top_candidate_id": "A",
                "abstain_reason": "low_confidence"
            }
        }))
        .await;
        let client = DecisionClient::from_base_url(Some(url));
        assert!(client
            .route_turn("explain rust lifetimes", false, 2, "s1")
            .await
            .is_none());

        let (url2, _h2) = spawn_mock_adapter(json!({
            "decision_id": "dec_abst_2",
            "outcome": {
                "status": "abstain",
                "winner_id": null,
                "top_candidate_id": "yes",
                "abstain_reason": "low_margin"
            }
        }))
        .await;
        let client2 = DecisionClient::from_base_url(Some(url2));
        assert!(
            !client2
                .detect_semantic_user_correction("I updated foo.rs", "actually check bar.rs", "s1")
                .await
        );
    }

    #[tokio::test]
    async fn speculate_tie_breaker_picks_decided_lane() {
        let (url, _handle) = spawn_mock_adapter(json!({
            "decision_id": "dec_spec_1",
            "outcome": { "status": "decision", "winner_id": "B", "top_candidate_id": "B" }
        }))
        .await;
        let client = DecisionClient::from_base_url(Some(url));
        let l0 = SpeculateLaneResult {
            lane: 0,
            label: "greedy".into(),
            temperature: 0.0,
            status: "ok".into(),
            verified_pass: true,
            score: 1.0,
            tir_hops: 1,
            tir_errors: 0,
            decode_tok_s: 100.0,
            elapsed_ms: 500,
            content: "verbose fix".into(),
            reasoning: String::new(),
            diff_preview: None,
            reason: "verified".into(),
        };
        let l1 = SpeculateLaneResult {
            lane: 1,
            label: "balanced".into(),
            content: "minimal clean fix".into(),
            ..l0.clone()
        };
        let (idx, id) = client
            .break_speculate_tie("fix null deref", &[&l0, &l1])
            .await
            .unwrap();
        assert_eq!(idx, 1);
        assert_eq!(id, "dec_spec_1");
    }

    #[tokio::test]
    async fn trajectory_quality_returns_decided_score() {
        let (url, _handle) = spawn_mock_adapter(json!({
            "decision_id": "dec_qual_1",
            "outcome": { "status": "decision", "winner_id": "score", "value": 8.5 }
        }))
        .await;
        let client = DecisionClient::from_base_url(Some(url));
        let (score, id) = client
            .score_trajectory_quality("fix bug", "patched and tested", "success", "s1")
            .await
            .unwrap();
        assert!((score - 8.5).abs() < 1e-6);
        assert_eq!(id, "dec_qual_1");
    }
}
