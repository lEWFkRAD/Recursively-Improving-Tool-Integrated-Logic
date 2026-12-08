use std::fs;

use modesty_core::{ChatMessage, ModestyConfig, ModestyRuntime, StreamEvent, TirEventParser};
use modesty_effects::{EffectDecision, EffectRequest};
use modesty_rsi::{TirHopRecord, TurnTrace};
use modesty_secrets::SecretVault;
use tempfile::tempdir;

#[tokio::test]
async fn end_to_end_secrets_redaction_and_rsi() {
    let dir = tempdir().unwrap();
    let mut vault = SecretVault::open_or_create_auto(dir.path(), None).unwrap();
    let raw_secret = "sk-modesty-super-secret-value-987654";
    vault.set("demo", "api_key", raw_secret).unwrap();

    let cfg = ModestyConfig {
        data_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    let sid = rt.create_session().await;
    let trace = TurnTrace {
        id: "trace-1".to_string(),
        ts: "2026-11-30T14:00:00Z".to_string(),
        session_id: sid.clone(),
        model: "inkling2-mini".to_string(),
        prompt_preview: format!("use key {raw_secret} please"),
        response_preview: format!("done with {raw_secret}"),
        prompt_tokens: 120,
        completion_tokens: 45,
        cached_prompt_tokens: 80,
        reasoning_tokens: 15,
        decode_tok_s: 340.0,
        tir_hops: vec![TirHopRecord {
            tool: "fs_inspect".to_string(),
            summary: format!("read token {raw_secret}"),
            ok: true,
            latency_ms: 0.8,
            ..Default::default()
        }],
        kv_rollbacks: 0,
        kv_tokens_reclaimed: 0,
        kv_folds: 0,
        kv_tokens_saved: 0,
        outer_kv_tokens_saved: 0,
        client_tool_calls: 1,
        tir_bypass_candidates: Some(1),
        verified_diff_applied: true,
        user_feedback: None,
        anomaly_tags: Vec::new(),
        ..Default::default()
    };

    let redactor = rt.vault.read().await.redactor();
    rt.rsi.record_turn(&trace, &redactor).unwrap();

    let recent = rt.rsi.recent(10).unwrap();
    assert_eq!(recent.len(), 1);
    assert!(!recent[0].prompt_preview.contains(raw_secret));
    assert!(recent[0].prompt_preview.contains("[REDACTED]"));
    assert!(!recent[0].tir_hops[0].summary.contains(raw_secret));

    let out_jsonl = dir.path().join("traces.jsonl");
    let count = rt.rsi.export_jsonl(&out_jsonl, 100).unwrap();
    assert_eq!(count, 1);
    let dumped = fs::read_to_string(&out_jsonl).unwrap();
    assert!(!dumped.contains(raw_secret));
    assert!(dumped.contains("[REDACTED]"));

    let updated = rt.rsi.set_latest_feedback(&sid, "good").unwrap();
    assert_eq!(updated.as_deref(), Some("trace-1"));
    let sc = rt.rsi.scorecard(50).unwrap();
    assert_eq!(sc.feedback_good, 1);
}

#[tokio::test]
async fn verified_diff_auto_and_approval_flow() {
    let dir = tempdir().unwrap();
    let target = dir.path().join("hello.txt");
    fs::write(&target, "alpha\nbeta\ngamma\n").unwrap();

    let diff =
        "--- a/hello.txt\n+++ b/hello.txt\n@@ -1,3 +1,3 @@\n alpha\n-beta\n+BETA_PATCHED\n gamma\n";

    let mut cfg = ModestyConfig {
        data_dir: dir.path().join("state").to_string_lossy().to_string(),
        ..Default::default()
    };
    cfg.policy.allowed_workspaces = vec![dir.path().to_string_lossy().to_string()];
    let vault = SecretVault::in_memory();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    let verified_req = EffectRequest::ApplyVerifiedDiff {
        repo_dir: dir.path().to_string_lossy().to_string(),
        diff: diff.to_string(),
        verified_badge: true,
    };
    let unverified_req = EffectRequest::ApplyVerifiedDiff {
        repo_dir: dir.path().to_string_lossy().to_string(),
        diff: diff.to_string(),
        verified_badge: false,
    };

    assert_eq!(rt.effects.evaluate(&verified_req), EffectDecision::Auto);
    assert_eq!(
        rt.effects.evaluate(&unverified_req),
        EffectDecision::Confirm
    );

    let sid = rt.create_session().await;
    let pending = rt.effects.queue_approval(&sid, unverified_req);
    assert_eq!(rt.effects.list_pending().len(), 1);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = rt.decide_approval(&pending.id, true, tx).await.unwrap();
    assert!(outcome.ok, "approval apply failed: {}", outcome.output);

    let patched = fs::read_to_string(&target).unwrap();
    assert!(patched.contains("BETA_PATCHED"));
    assert!(rt.effects.list_pending().is_empty());

    let ev = rx.try_recv().unwrap();
    assert!(matches!(ev, StreamEvent::ToolExecuted { .. }));

    let audit = rt.effects.audit_recent(5).unwrap();
    assert!(!audit.is_empty());
    assert_eq!(audit[0].decision, "approved");
}

#[tokio::test]
async fn tir_parser_and_session_fts() {
    let mut parser = TirEventParser::new();
    let evs = parser.feed_reasoning(
        "[tir:fs_inspect] outline serve.py => 12 symbols (0.7ms)\n\
         [python_calc] 6 * 7 => 42 (34.2ms)\n\
         [tir:kv-rollback] reclaimed 230 failed tokens after python_calc error\n",
    );
    assert!(evs
        .iter()
        .any(|e| matches!(e, StreamEvent::TirHop { tool, .. } if tool == "fs_inspect")));
    assert!(evs
        .iter()
        .any(|e| matches!(e, StreamEvent::TirHop { tool, .. } if tool == "python_calc")));
    assert!(evs.iter().any(|e| matches!(
        e,
        StreamEvent::KvRollback {
            tokens_reclaimed: 230,
            ..
        }
    )));

    let dir = tempdir().unwrap();
    let cfg = ModestyConfig {
        data_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();

    let sid = rt.create_session().await;
    rt.sessions
        .append_message(
            &sid,
            &ChatMessage {
                role: "user".to_string(),
                content: "Check basalt kernel_merge latency".to_string(),
                reasoning_content: None,
                tool_call_id: None,
                name: None,
                tool_calls: None,
                images: None,
                tir_hops: None,
            },
        )
        .await
        .unwrap();

    let hits = rt.sessions.search("kernel_merge").await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, sid);
}
