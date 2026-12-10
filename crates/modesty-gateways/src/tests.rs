#[allow(unused_imports)]
use crate::*;
#[allow(unused_imports)]
use anyhow::{Context, Result};
#[allow(unused_imports)]
use axum::{
    body::{Body, Bytes},
    extract::{Form, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse,
    },
    routing::{delete, get, patch, post},
    Json, Router,
};
#[allow(unused_imports)]
use modesty_core::{
    normalize_session_origin, BasaltStatus, ChatMessage, MemorySnapshot, ModestyConfig,
    ModestyRuntime, MorningDeskSnapshot, NewSentinelCase, SentinelCase, SessionSummary,
    SpeculateEvent, SpeculateOptions, StreamEvent, ThinkingLevel,
};
#[allow(unused_imports)]
use modesty_effects::{
    AuditRecord, AuditVerifyReport, EffectDecision, EffectOutcome, EffectPolicy, PendingApproval,
};
#[allow(unused_imports)]
use modesty_rsi::{RsiScorecard, RsiTrainConfig};
#[allow(unused_imports)]
use serde::{Deserialize, Serialize};
#[allow(unused_imports)]
use serde_json::{json, Value};
#[allow(unused_imports)]
use std::collections::{BTreeMap, HashMap};
#[allow(unused_imports)]
use std::convert::Infallible;
#[allow(unused_imports)]
use std::io::{Read, Seek, SeekFrom};
#[allow(unused_imports)]
use std::path::{Component, Path as FsPath, PathBuf};
#[allow(unused_imports)]
use std::sync::{Arc, OnceLock};
#[allow(unused_imports)]
use std::time::Duration;
#[allow(unused_imports)]
use tokio::sync::Mutex as TokioMutex;
#[allow(unused_imports)]
use tokio::task::JoinHandle;
#[allow(unused_imports)]
use tracing::{info, warn};

/// /api/health memory figures must be real on both Linux (/proc) and
/// Windows (kernel32), not the all-zero fallback.
#[cfg(any(target_os = "linux", windows))]
#[test]
fn memory_stats_are_populated_and_consistent() {
    let (rss, process_swap) = read_process_memory_mib();
    assert!(rss > 0.0, "process RSS should be non-zero, got {rss}");
    assert!(process_swap >= 0.0);

    let (swap_total, swap_free, mem_total, mem_avail) = read_system_memory_mib();
    assert!(mem_total > 0.0, "total RAM should be non-zero");
    assert!(mem_avail > 0.0 && mem_avail <= mem_total);
    assert!(swap_total >= 0.0 && swap_free >= 0.0 && swap_free <= swap_total);
    assert!(rss < mem_total, "RSS {rss} MiB exceeds RAM {mem_total} MiB");

    // The page file query, not the commit-based fallback, should work.
    #[cfg(windows)]
    {
        let (total, in_use) = win_mem::page_file_usage().expect("page file query");
        assert!(in_use <= total);
    }
}

#[test]
fn telegram_file_url_uses_file_prefix() {
    let base = "https://api.telegram.org/bot123:ABC";
    let url = telegram_file_url(base, "photos/file_1.jpg");
    assert_eq!(
        url,
        "https://api.telegram.org/file/bot123:ABC/photos/file_1.jpg"
    );
}

#[test]
fn web_ui_has_required_markers() {
    assert!(WEB_UI_HTML.contains("/api/status"));
    assert!(WEB_UI_HTML.contains("/api/chat"));
    assert!(WEB_UI_HTML.contains("/api/rsi"));
    assert!(WEB_UI_HTML.contains("/api/approvals"));
    assert!(WEB_UI_HTML.contains("/api/sessions"));
    assert!(WEB_UI_HTML.contains("/api/rsi/feedback"));
    assert!(WEB_UI_HTML.contains("tool_call_pending"));
    assert!(WEB_UI_HTML.contains("Basalt") || WEB_UI_HTML.contains("basalt"));
}

#[test]
fn nous_usage_response_shapes() {
    let missing = nous_usage_response(None, 1_700_000_000);
    assert_eq!(missing["available"], json!(false));
    let bad = nous_usage_response(Some("not json"), 1_700_000_000);
    assert_eq!(bad["available"], json!(false));
    let ok = nous_usage_response(
        Some(
            r#"{"fetched_at": 1699996400, "account": {"available": true, "plan": "Hermes Ultra"}}"#,
        ),
        1_700_000_000,
    );
    assert_eq!(ok["account"]["plan"], json!("Hermes Ultra"));
    assert_eq!(ok["age_seconds"], json!(3600));
    assert_eq!(ok["stale"], json!(false));
    let stale = nous_usage_response(Some(r#"{"fetched_at": 1699990000}"#), 1_700_000_000);
    assert_eq!(stale["stale"], json!(true));
}

#[test]
fn artifact_stable_id_matches_ios() {
    // Vectors computed with SHA256("{kind}|{content}"), first 12 bytes hex —
    // the same construction as ArtifactItem.stableId in ArtifactLibrary.swift.
    assert_eq!(
        artifact_stable_id("code", "hello"),
        "f1e699e924c89f98cd690027"
    );
    assert_eq!(
        artifact_stable_id("file", "/tmp/x/report.html"),
        "43767fc77b7555ce42e1461b"
    );
    assert_eq!(
        artifact_stable_id("html", "<html><head><title>T</title></head></html>"),
        "179e6b1267de74920d7a6bcc"
    );
}

#[test]
fn artifact_extraction_parity() {
    let session = SessionSummary {
        id: "s1".to_string(),
        title: "Test session".to_string(),
        updated_at: "2026-12-04T10:00:00Z".to_string(),
        message_count: 3,
        scope: None,
        origin: None,
    };
    let code_msg = ChatMessage {
            role: "assistant".to_string(),
            content: "Here:\n```rust\nfn main() {\n    let a = 1;\n    let b = 2;\n    println!\"{}\", a + b);\n}\n```\n".to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        };
    let html_msg = ChatMessage {
        role: "assistant".to_string(),
        content:
            "<!doctype html>\n<html><head><title>Demo Page</title></head>\n<body>hi</body></html>"
                .to_string(),
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    };
    let file_msg = ChatMessage {
        role: "assistant".to_string(),
        content: String::new(),
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: Some(json!([{
            "function": {
                "name": "file_attach",
                "arguments": "{\"path\": \"/tmp/x/report.html\", \"label\": \"Report\"}"
            }
        }])),
        images: None,
        tir_hops: None,
    };
    let short_msg = ChatMessage {
        role: "assistant".to_string(),
        content: "```python\nprint(1)\nprint(2)\n```".to_string(),
        reasoning_content: None,
        tool_call_id: None,
        name: None,
        tool_calls: None,
        images: None,
        tir_hops: None,
    };
    let all = collect_artifacts(&[(session, vec![code_msg, html_msg, file_msg, short_msg])]);
    // 2-line python fence is below the >= 4 line rule and must not appear.
    assert_eq!(all.len(), 3);
    let by_kind: std::collections::HashMap<&str, &ArtifactRecord> =
        all.iter().map(|a| (a.kind.as_str(), a)).collect();
    let code = by_kind["code"];
    assert_eq!(code.title, "fn main() {");
    assert_eq!(code.subtitle, "rust · 5 lines");
    assert_eq!(code.language.as_deref(), Some("rust"));
    assert_eq!(code.id, artifact_stable_id("code", &code.content));
    let html = by_kind["html"];
    assert_eq!(html.title, "Demo Page");
    assert_eq!(html.subtitle, "3 lines · HTML app");
    let file = by_kind["file"];
    assert_eq!(file.title, "Report");
    assert_eq!(file.subtitle, "report.html");
    assert_eq!(file.content, "/tmp/x/report.html");
    assert_eq!(file.session_id, "s1");
    assert_eq!(file.message_index, 2);
}

#[tokio::test]
async fn create_session_accepts_empty_valid_and_non_json_bodies() {
    let tmp_dir = std::env::temp_dir().join(format!("modesty-gw-test-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::new();
    let url = format!("http://{addr}/api/sessions");

    // Empty body: the historical create call.
    let resp = client.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let created: Value = resp.json().await.unwrap();
    assert!(created["id"].as_str().is_some_and(|s| !s.is_empty()));

    // Valid JSON body: the origin field is honored.
    let resp = client
        .post(&url)
        .json(&json!({"origin": "TestBox"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let created: Value = resp.json().await.unwrap();
    assert_eq!(created["origin"], "TestBox");

    // Non-JSON body: must not 400. The pre-origin handler ignored the
    // body entirely, and existing clients may post form/plain bodies.
    let resp = client
        .post(&url)
        .header("content-type", "text/plain")
        .body("not json")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let created: Value = resp.json().await.unwrap();
    assert!(created["id"].as_str().is_some_and(|s| !s.is_empty()));

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn build_router_creates() {
    // Router construction must not panic; runtime is opaque here.
    // Use a minimal check via type-level assertion.
    fn _takes_router(_r: Router) {}
    let _ = _takes_router;
}

#[tokio::test]
async fn sovereign_studio_endpoints_end_to_end() {
    let tmp_dir = std::env::temp_dir().join(format!("modesty-gw-test-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp_dir.join("data");
    let repo_dir = tmp_dir.join("repo");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::write(repo_dir.join("sample.txt"), "before\n").unwrap();
    std::fs::write(
        data_dir.join("dream-journal.md"),
        "## Dream Test\nConsolidated 5 sessions.\n",
    )
    .unwrap();
    std::fs::write(
        data_dir.join("rsi_frontier_queue.jsonl"),
        "{\"id\":\"q1\",\"domain\":\"code\",\"prompt_preview\":\"test\",\"included\":true}\n",
    )
    .unwrap();
    std::fs::create_dir_all(data_dir.join("proposals")).unwrap();
    std::fs::write(
        data_dir.join("proposals/p1.json"),
        r#"{"id":"p1","title":"TIR fix","layer":"harness","status":"pending"}"#,
    )
    .unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let base = format!("http://{addr}");

    // 1. Scopes GET & POST active
    let sc: Value = client
        .get(format!("{base}/api/scopes"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sc["active"], "default");
    assert!(sc["scopes"].as_array().unwrap().len() >= 5);

    let set_sc: Value = client
        .post(format!("{base}/api/scopes/active"))
        .json(&json!({"scope": "accounting"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set_sc["ok"], true);
    assert_eq!(set_sc["active"], "accounting");
    assert_eq!(set_sc["active_definition"]["no_rsi_export"], true);

    // 2. Audit verify
    let av: Value = client
        .post(format!("{base}/api/audit/verify"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(av["ok"], true);

    // 3. Melange offline Rule Zero honesty (point to an unused port if unset)
    std::env::set_var("MODESTY_MELANGE_URL", "http://127.0.0.1:1");
    let mel: Value = client
        .get(format!("{base}/api/melange/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mel["online"], false);
    assert!(mel["locked_reason"]
        .as_str()
        .unwrap()
        .contains("melange_service"));

    // 4. Sentinel webhook ingest (no mutation) -> list -> approve (applies diff + audits)
    let diff = "--- a/sample.txt\n+++ b/sample.txt\n@@ -1,1 +1,1 @@\n-before\n+after\n";
    let ingested: Value = client
        .post(format!("{base}/api/webhook/sentinel"))
        .json(&json!({
            "source": "code",
            "title": "unit test broke",
            "summary": "sample.txt mismatch",
            "proof": "Reproduced in bwrap (15ms)",
            "repo_path": repo_dir.to_string_lossy(),
            "diff": diff,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ingested["ok"], true);
    assert_eq!(ingested["created"], true);
    let cid = ingested["case"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("sample.txt")).unwrap(),
        "before\n"
    );

    let cases: Value = client
        .get(format!("{base}/api/sentinels/cases"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cases["open_count"], 1);

    let approved: Value = client
        .post(format!("{base}/api/sentinels/cases/{cid}/approve"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(approved["ok"], true);
    assert_eq!(approved["case"]["status"], "approved");
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("sample.txt")).unwrap(),
        "after\n"
    );

    // Verify audit chain now has 1 verified chained record from sentinel approve
    let av2: Value = client
        .post(format!("{base}/api/audit/verify"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(av2["ok"], true);
    assert_eq!(av2["verified"], 1);

    // 5. Morning Desk + Queue Toggle + Proposals + Promote (no staged pack -> Rule Zero)
    let md: Value = client
        .get(format!("{base}/api/morning-desk"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(md["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(md["frontier_queue"][0]["included"], true);

    let tog: Value = client
        .post(format!("{base}/api/morning-desk/queue/toggle"))
        .json(&json!({"id": "q1"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tog["ok"], true);
    assert_eq!(tog["item"]["included"], false);

    let props: Value = client
        .get(format!("{base}/api/proposals"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(props["count"], 1);

    let prom: Value = client
        .post(format!("{base}/api/morning-desk/promote"))
        .json(&json!({"action": "promote"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prom["ok"], false);
    assert!(prom["locked_reason"]
        .as_str()
        .unwrap()
        .contains("staged_pack.json"));

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn persist_uploaded_attachments_handles_images_text_and_binary() {
    use base64::Engine;
    let tmp = std::env::temp_dir().join(format!("modesty-upload-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();

    let png_b64 = base64::engine::general_purpose::STANDARD.encode([0x89u8, b'P', b'N', b'G']);
    let img_url = format!("data:image/png;base64,{png_b64}");
    let txt_b64 = base64::engine::general_purpose::STANDARD.encode(b"hello synthwave\n");
    let bin_b64 = base64::engine::general_purpose::STANDARD.encode([0x00u8, 0x01, 0x02, 0xFF]);

    let files = vec![
        UploadedFile {
            name: "../../evil/notes.md".into(),
            mime: "text/markdown".into(),
            data: format!("data:text/markdown;base64,{txt_b64}"),
        },
        UploadedFile {
            name: "report.pdf".into(),
            mime: "application/pdf".into(),
            data: bin_b64,
        },
    ];

    let (imgs, notes) = persist_uploaded_attachments(&tmp, std::slice::from_ref(&img_url), &files);
    assert_eq!(imgs.len(), 1);
    assert_eq!(imgs[0], img_url);
    assert_eq!(notes.len(), 3);
    assert!(notes[0].contains("[Attached image #1"));
    assert!(notes[1].contains("[Attached file: notes.md"));
    assert!(notes[1].contains("hello synthwave"));
    assert!(!notes[1].contains(".."));
    assert!(notes[2].contains("[Attached file: report.pdf (application/pdf"));

    let saved: Vec<_> = std::fs::read_dir(tmp.join("uploads"))
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(saved.len(), 3);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn harness_ergonomics_http_routes_end_to_end() {
    let tmp_dir = std::env::temp_dir().join(format!("modesty-ergo-gw-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp_dir.join("data");
    let repo_dir = tmp_dir.join("repo");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&repo_dir).unwrap();

    // Init temp git repo for checkpoint routes
    for args in [
        vec!["init"],
        vec!["config", "user.email", "test@modesty.local"],
        vec!["config", "user.name", "Modesty Test"],
    ] {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(&args)
            .status()
            .unwrap();
        assert!(st.success());
    }
    std::fs::write(repo_dir.join("notes.txt"), "initial\n").unwrap();
    assert!(std::process::Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["add", "-A"])
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .args(["commit", "-m", "init"])
        .status()
        .unwrap()
        .success());

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: repo_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    let sid = rt.create_session().await;
    rt.sessions
        .save_session_todos(
            &sid,
            &[
                modesty_core::TodoItem {
                    id: "1".into(),
                    content: "Build Wave 2".into(),
                    status: "active".into(),
                },
                modesty_core::TodoItem {
                    id: "2".into(),
                    content: "Verify tests".into(),
                    status: "pending".into(),
                },
            ],
        )
        .await
        .unwrap();

    // Spawn a background task + create a checkpoint
    let bg = rt
        .bg_tasks
        .spawn_task(
            "echo task_banner; sleep 30",
            &repo_dir,
            Some("demo server"),
            rt.redactor.clone(),
        )
        .await
        .unwrap();
    rt.checkpoints
        .create_checkpoint(&sid, "turn-cp-1", "before edit")
        .unwrap();
    std::fs::write(repo_dir.join("notes.txt"), "edited\n").unwrap();

    let app = build_router(rt.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let base = format!("http://{addr}");

    // 1. GET /api/todos/:session
    let todos: Value = client
        .get(format!("{base}/api/todos/{sid}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(todos["session_id"], sid);
    assert_eq!(todos["items"].as_array().unwrap().len(), 2);
    assert_eq!(todos["items"][0]["content"], "Build Wave 2");

    // 2. GET /api/tasks, GET /api/tasks/:id/output, POST /api/tasks/:id/kill
    let tasks: Value = client
        .get(format!("{base}/api/tasks"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tasks["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(tasks["tasks"][0]["id"], bg.id);

    for _ in 0..20 {
        let out: Value = client
            .get(format!("{base}/api/tasks/{}/output?tail=20", bg.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if out["output"].as_str().unwrap_or("").contains("task_banner") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let killed: Value = client
        .post(format!("{base}/api/tasks/{}/kill", bg.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(killed["ok"], true);
    assert_eq!(killed["status"], "killed");

    // 3. GET /api/checkpoints/:session & POST /api/checkpoints/:session/:turn/restore
    let cps: Value = client
        .get(format!("{base}/api/checkpoints/{sid}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cps["checkpoints"].as_array().unwrap().len(), 1);
    assert_eq!(cps["checkpoints"][0]["turn_id"], "turn-cp-1");

    let restored: Value = client
        .post(format!("{base}/api/checkpoints/{sid}/turn-cp-1/restore"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restored["ok"], true);
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("notes.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "initial\n"
    );

    // 4. POST /api/ask/:id (404 when missing, 200 when pending)
    let missing = client
        .post(format!("{base}/api/ask/does-not-exist"))
        .json(&json!({"answer": "hi", "selected": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let (ask_tx, mut ask_rx) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let rt_wait = rt.clone();
    let ask_task = tokio::spawn(async move {
        rt_wait
            .wait_ask_user(
                "Pick mode".into(),
                vec!["fast".into(), "safe".into()],
                false,
                std::time::Duration::from_secs(5),
                &ask_tx,
            )
            .await
    });
    let ask_id = match ask_rx.recv().await.unwrap() {
        StreamEvent::AskUser { id, .. } => id,
        other => panic!("expected AskUser, got {:?}", other),
    };
    let resolved: Value = client
        .post(format!("{base}/api/ask/{ask_id}"))
        .json(&json!({"answer": "safe", "selected": ["safe"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolved["ok"], true);
    let outcome = ask_task.await.unwrap();
    assert!(outcome.ok);
    assert!(outcome.output.contains("safe"));

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn extract_openai_images_handles_multimodal_payloads() {
    let content = json!([
        {"type": "text", "text": "Check my markup"},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAA"}},
        {"type": "image_url", "image_url": "data:image/png;base64,BBB"}
    ]);
    assert_eq!(extract_openai_text(&content), "Check my markup");
    assert_eq!(
        extract_openai_images(&content),
        vec![
            "data:image/png;base64,AAA".to_string(),
            "data:image/png;base64,BBB".to_string()
        ]
    );
}

#[test]
fn voice_mime_allowlist_and_webm_before_opus() {
    assert_eq!(
        sanitize_audio_mime("audio/webm;codecs=opus"),
        Some(("audio/webm", "webm"))
    );
    assert_eq!(
        sanitize_audio_mime("audio/ogg; codecs=opus"),
        Some(("audio/ogg", "ogg"))
    );
    assert_eq!(
        sanitize_audio_mime("audio/x-wav"),
        Some(("audio/wav", "wav"))
    );
    assert_eq!(sanitize_audio_mime("audio/mp4"), Some(("audio/mp4", "m4a")));
    assert_eq!(
        sanitize_audio_mime("audio/flac"),
        Some(("audio/flac", "flac"))
    );
    // Header injection / unsupported MIME rejected
    assert_eq!(sanitize_audio_mime("audio/wav\r\nX-Injected: 1"), None);
    assert_eq!(sanitize_audio_mime("text/html"), None);
}

#[test]
fn hmac_sha1_matches_rfc2202_vector() {
    // RFC 2202 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
    let mac = hmac_sha1(b"Jefe", b"what do ya want for nothing?");
    let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
}

#[tokio::test]
async fn serve_file_denylist_traversal_and_security_headers() {
    let tmp = std::env::temp_dir().join(format!("modesty-file-sec-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    let uploads_dir = data_dir.join("uploads");
    let work_dir = tmp.join("workspace");
    let outside_dir = tmp.join("outside");
    std::fs::create_dir_all(&uploads_dir).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: work_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Ensure real/extra secret files exist after vault initialization
    let _ = std::fs::write(data_dir.join("apns_key.p8"), "private-p8");
    let _ = std::fs::write(data_dir.join("gateway_token"), "tok-secret");
    if !data_dir.join("vault.enc").exists() {
        std::fs::write(data_dir.join("vault.enc"), "encrypted-vault").unwrap();
    }
    std::fs::write(work_dir.join("leak.db"), "sqlite-bytes").unwrap();
    std::fs::write(
        work_dir.join("index.html"),
        "<h1>Hello</h1><script>1</script>",
    )
    .unwrap();
    std::fs::write(work_dir.join("pic.svg"), "<svg></svg>").unwrap();
    std::fs::write(uploads_dir.join("clip.bin"), b"0123456789abcdef").unwrap();
    std::fs::write(outside_dir.join("secret.txt"), "outside").unwrap();

    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let base = format!("http://{addr}");

    // Hard denylist: master.key, vault.enc, apns_key.p8, gateway_token, *.db, ../ traversal -> 403
    for denied in [
        data_dir.join("master.key").to_string_lossy().to_string(),
        data_dir.join("vault.enc").to_string_lossy().to_string(),
        data_dir.join("apns_key.p8").to_string_lossy().to_string(),
        data_dir.join("gateway_token").to_string_lossy().to_string(),
        "~/.modesty/master.key".to_string(),
        "~/.modesty/apns_key.p8".to_string(),
        work_dir.join("leak.db").to_string_lossy().to_string(),
        format!("{}/../outside/secret.txt", work_dir.display()),
        outside_dir.join("secret.txt").to_string_lossy().to_string(),
    ] {
        let resp = client
            .get(format!("{base}/api/file"))
            .query(&[("path", denied.as_str())])
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "expected 403 for denied path {denied}"
        );
    }

    // Allowed HTML file gets X-Content-Type-Options: nosniff + sandbox CSP
    let html_resp = client
        .get(format!("{base}/api/file"))
        .query(&[(
            "path",
            work_dir.join("index.html").to_string_lossy().as_ref(),
        )])
        .send()
        .await
        .unwrap();
    assert_eq!(html_resp.status(), StatusCode::OK);
    assert_eq!(
        html_resp
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let csp = html_resp
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        csp.contains("sandbox allow-scripts"),
        "missing sandbox CSP: {csp}"
    );

    // Allowed SVG file also gets sandbox CSP + nosniff
    let svg_resp = client
        .get(format!("{base}/api/file"))
        .query(&[("path", work_dir.join("pic.svg").to_string_lossy().as_ref())])
        .send()
        .await
        .unwrap();
    assert_eq!(svg_resp.status(), StatusCode::OK);
    assert!(svg_resp.headers().contains_key("content-security-policy"));
    assert_eq!(
        svg_resp
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );

    // Allowed upload file supports bounded Range streaming (206 Partial Content)
    let range_resp = client
        .get(format!("{base}/api/file"))
        .query(&[(
            "path",
            uploads_dir.join("clip.bin").to_string_lossy().as_ref(),
        )])
        .header("Range", "bytes=4-9")
        .send()
        .await
        .unwrap();
    assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range_resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok()),
        Some("bytes 4-9/16")
    );
    assert_eq!(range_resp.bytes().await.unwrap().as_ref(), b"456789");

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn public_host_auth_case_insensitive_cookie_and_csrf_guard() {
    // MOD-24: DEFAULT_PUBLIC_HOST ships empty; tests pin the host they exercise.
    std::env::set_var("MODESTY_PUBLIC_HOST", "modesty.onyxisystems.com");
    let tmp = std::env::temp_dir().join(format!("modesty-auth-sec-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    let uploads_dir = data_dir.join("uploads");
    std::fs::create_dir_all(&uploads_dir).unwrap();
    std::fs::write(data_dir.join("gateway_token"), "super-secret-token-42\n").unwrap();
    std::fs::write(uploads_dir.join("hello.txt"), "hi-ios").unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = format!("http://{addr}");

    // 1. Case-insensitive public host WITHOUT token -> 401
    let unauth = client
        .get(format!("{base}/api/health"))
        .header("Host", "MODESTY.ONYXISYSTEMS.COM:443")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // 2. Bearer token on case-insensitive public host -> 200
    let with_bearer = client
        .get(format!("{base}/api/health"))
        .header("Host", "MODESTY.ONYXISYSTEMS.COM")
        .header("Authorization", "Bearer super-secret-token-42")
        .send()
        .await
        .unwrap();
    assert_eq!(with_bearer.status(), StatusCode::OK);

    // 3. POST /api/auth/login sets HttpOnly; Secure; SameSite=Lax cookie on public host
    let login = client
        .post(format!("{base}/api/auth/login"))
        .header("Host", "MODESTY.ONYXISYSTEMS.COM")
        .header("Origin", "https://modesty.onyxisystems.com")
        .json(&json!({"token": "super-secret-token-42"}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);
    let set_cookie = login
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(set_cookie.contains("modesty_session=super-secret-token-42"));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("Secure"));
    assert!(set_cookie.contains("SameSite=Lax"));

    // 4. Cookie auth on public host -> 200
    let with_cookie = client
        .get(format!("{base}/api/health"))
        .header("Host", "MODESTY.ONYXISYSTEMS.COM")
        .header("Cookie", "modesty_session=super-secret-token-42")
        .send()
        .await
        .unwrap();
    assert_eq!(with_cookie.status(), StatusCode::OK);

    // 5. Native iOS ?token= still works on /api/file
    let media_qtok = client
        .get(format!("{base}/api/file"))
        .query(&[
            (
                "path",
                uploads_dir.join("hello.txt").to_string_lossy().as_ref(),
            ),
            ("token", "super-secret-token-42"),
        ])
        .header("Host", "modesty.onyxisystems.com")
        .send()
        .await
        .unwrap();
    assert_eq!(media_qtok.status(), StatusCode::OK);
    assert_eq!(media_qtok.text().await.unwrap(), "hi-ios");

    // 6. Initial GET /?token= redirects to / and sets cookie (strips ?token= from URL)
    let boot = client
        .get(format!("{base}/?token=super-secret-token-42"))
        .header("Host", "MODESTY.ONYXISYSTEMS.COM")
        .send()
        .await
        .unwrap();
    assert_eq!(boot.status(), StatusCode::FOUND);
    assert_eq!(
        boot.headers().get("location").and_then(|v| v.to_str().ok()),
        Some("/")
    );
    assert!(boot.headers().contains_key("set-cookie"));

    // 7. CSRF Origin guard blocks untrusted cross-origin POST, allows localhost/public/no-Origin
    let blocked_csrf = client
        .post(format!("{base}/api/sessions"))
        .header("Origin", "https://evil.attacker.example")
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_csrf.status(), StatusCode::FORBIDDEN);

    let allowed_local = client
        .post(format!("{base}/api/sessions"))
        .header("Origin", "http://127.0.0.1:7777")
        .send()
        .await
        .unwrap();
    assert_eq!(allowed_local.status(), StatusCode::OK);

    let allowed_no_origin = client
        .post(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed_no_origin.status(), StatusCode::OK);

    // 8. Push register rejects invalid APNs tokens with 400
    let bad_push = client
        .post(format!("{base}/api/push/register"))
        .json(&json!({"token": "../not-hex"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_push.status(), StatusCode::BAD_REQUEST);

    // 9. Twilio webhook fails closed (503) when unconfigured
    let uncfg_sms = client
        .post(format!("{base}/api/sms/twilio"))
        .form(&[("From", "+15551234567"), ("Body", "hi")])
        .send()
        .await
        .unwrap();
    assert_eq!(uncfg_sms.status(), StatusCode::SERVICE_UNAVAILABLE);

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn morning_desk_promote_fails_closed_on_missing_or_low_gates() {
    let tmp = std::env::temp_dir().join(format!("modesty-promote-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let base = format!("http://{addr}");

    // 1. Missing required gates in staged_pack.json -> FAIL-CLOSED (ok: false)
    std::fs::write(
        data_dir.join("staged_pack.json"),
        r#"{"pack_name":"cand.basalt","bfcl_600":95.0}"#,
    )
    .unwrap();
    let missing_res: Value = client
        .post(format!("{base}/api/morning-desk/promote"))
        .json(&json!({"action": "promote"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(missing_res["ok"], false);
    assert_eq!(missing_res["validated"], false);
    let failed = missing_res["failed_gates"].as_array().unwrap();
    assert!(
        failed.len() >= 3,
        "expected missing blind192/tir/draft_tok_s failures: {failed:?}"
    );

    // 2. Nested `gates.{bfcl_600, blind192, tir_v41, draft_tok_s}` all passing -> ok: true
    std::fs::write(
        data_dir.join("staged_pack.json"),
        r#"{
                "pack_name": "cand.basalt",
                "gates": {
                    "bfcl_600": 93.5,
                    "blind192": 95.2,
                    "tir_v41": 98.0,
                    "tir_baseline": 96.0,
                    "draft_tok_s": 420.0
                }
            }"#,
    )
    .unwrap();
    let pass_res: Value = client
        .post(format!("{base}/api/morning-desk/promote"))
        .json(&json!({"action": "promote"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pass_res["ok"], true);
    assert_eq!(pass_res["validated"], true);

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn speculate_apply_melange_validation_and_twilio_hmac() {
    let tmp = std::env::temp_dir().join(format!("modesty-spec-twilio-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    let repo_dir = tmp.join("repo");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::write(repo_dir.join("demo.txt"), "old\n").unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: repo_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let mut vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    vault
        .set("sms", "auth_token", "twilio-secret-token")
        .unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let base = format!("http://{addr}");

    // 1. POST /api/speculate/apply applies diff cleanly & audits
    let diff = "--- a/demo.txt\n+++ b/demo.txt\n@@ -1,1 +1,1 @@\n-old\n+new\n";
    let applied: Value = client
        .post(format!("{base}/api/speculate/apply"))
        .json(&json!({
            "repo_dir": repo_dir.to_string_lossy(),
            "diff": diff,
            "verified_pass": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(applied["ok"], true);
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("demo.txt")).unwrap(),
        "new\n"
    );

    // 2. Melange proxy rejects path traversal parameters with 400
    let bad_mel = client
        .get(format!("{base}/api/melange/step"))
        .query(&[("store", "../etc"), ("branch", "main")])
        .send()
        .await
        .unwrap();
    assert_eq!(bad_mel.status(), StatusCode::BAD_REQUEST);

    // 3. Twilio webhook rejects missing/bad HMAC signature with 403, accepts valid HMAC-SHA1
    let missing_sig = client
        .post(format!("{base}/api/sms/twilio"))
        .form(&[("From", "+15551234567"), ("Body", "/rsi")])
        .send()
        .await
        .unwrap();
    assert_eq!(missing_sig.status(), StatusCode::FORBIDDEN);

    let bad_sig = client
        .post(format!("{base}/api/sms/twilio"))
        .header("X-Twilio-Signature", "invalid-sig")
        .form(&[("From", "+15551234567"), ("Body", "/rsi")])
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sig.status(), StatusCode::FORBIDDEN);

    let mut params = BTreeMap::new();
    params.insert("From".to_string(), "+15551234567".to_string());
    params.insert("Body".to_string(), "/rsi".to_string());
    let expected_url = format!("http://{addr}/api/sms/twilio");
    let valid_sig = compute_twilio_signature("twilio-secret-token", &expected_url, &params);
    let ok_sms = client
        .post(format!("{base}/api/sms/twilio"))
        .header("X-Twilio-Signature", valid_sig)
        .form(&params)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_sms.status(), StatusCode::OK);
    let xml = ok_sms.text().await.unwrap();
    assert!(xml.contains("<Response><Message>Modesty RSI:"));

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn jobs_api_endpoints_work_end_to_end() {
    use modesty_core::jobs::{
        Actor, ActorRole, Budget, ExpectSpec, Idempotency, JobPlan, StepAction, StepClass,
        StepSpec, VersionPin, PLAN_SCHEMA_VERSION,
    };

    let tmp = std::env::temp_dir().join(format!("modesty-jobs-api-test-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Seed a durable job with a confirm_first step + verify step
    let plan = JobPlan {
        schema: PLAN_SCHEMA_VERSION,
        goal: "Gateway jobs UI test".to_string(),
        scope: "code".to_string(),
        workdir: ".".to_string(),
        git_repo: None,
        git_base_ref: None,
        pin: VersionPin::current("test-build", "inkling2-mini", "default", "bf16"),
        budget: Budget::default(),
        est_minutes: 5,
        steps: vec![
            StepSpec {
                id: "step_confirm".to_string(),
                title: "Needs operator approval".to_string(),
                class: StepClass::ConfirmFirst,
                idempotency: Idempotency::Keyed,
                action: StepAction::WriteFile {
                    path: "out.txt".to_string(),
                    content: "approved".to_string(),
                },
                loop_passes: 1,
                est_ms: 1000,
                expect: None,
                worker: String::new(),
                handoff_ttl_ms: None,
                on_expire: Default::default(),
            },
            StepSpec {
                id: "step_verify".to_string(),
                title: "Verify out.txt".to_string(),
                class: StepClass::Verify,
                idempotency: Idempotency::Keyed,
                action: StepAction::Noop,
                loop_passes: 0,
                est_ms: 500,
                expect: Some(ExpectSpec {
                    file: "out.txt".to_string(),
                    exists: true,
                    contains: Some("approved".to_string()),
                    ..Default::default()
                }),
                worker: String::new(),
                handoff_ttl_ms: None,
                on_expire: Default::default(),
            },
        ],
    };
    let sys = Actor::new("test", ActorRole::System);
    let job_id = rt.jobs.create_job(&plan, &sys).unwrap();

    let app = build_router(rt.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    // 1. GET /api/jobs
    let list: Value = client
        .get(format!("{base}/api/jobs"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["ok"], true);
    assert_eq!(list["summary"]["total"], 1);
    assert_eq!(list["jobs"][0]["job_id"], job_id);

    // 2. GET /api/jobs/:id
    let detail: Value = client
        .get(format!("{base}/api/jobs/{job_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["ok"], true);
    assert_eq!(detail["state"]["plan"]["goal"], "Gateway jobs UI test");

    // 3. POST /api/jobs/:id/control (pause, then invalid -> 400, then run)
    let paused: Value = client
        .post(format!("{base}/api/jobs/{job_id}/control"))
        .json(&json!({ "control": "pause" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(paused["ok"], true);
    assert_eq!(paused["state"]["control"], "pause");

    let bad_ctrl = client
        .post(format!("{base}/api/jobs/{job_id}/control"))
        .json(&json!({ "control": "explode" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ctrl.status(), StatusCode::BAD_REQUEST);

    let resumed: Value = client
        .post(format!("{base}/api/jobs/{job_id}/control"))
        .json(&json!({ "control": "run" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resumed["ok"], true);
    assert_eq!(resumed["state"]["control"], "run");

    // 4. POST /api/jobs/:id/approve (resolves current step automatically when omitted)
    let approved: Value = client
        .post(format!("{base}/api/jobs/{job_id}/approve"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(approved["ok"], true);
    assert_eq!(approved["step_id"], "step_confirm");
    assert!(approved["state"]["approvals"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "step_confirm"));

    // 5. POST /api/jobs/:id/deny on explicit step
    let denied: Value = client
        .post(format!("{base}/api/jobs/{job_id}/deny"))
        .json(&json!({ "step_id": "step_verify" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(denied["ok"], true);
    assert!(denied["state"]["denied"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "step_verify"));

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn subagents_api_endpoints_work_end_to_end() {
    let tmp = std::env::temp_dir().join(format!("modesty-subagents-gw-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Seed a persisted subagent run into sessions.db so we can exercise list, detail, 404, and status
    let seeded = modesty_core::SubagentInfo {
        id: "sub-seed0001".to_string(),
        parent_session_id: "sess-xyz".to_string(),
        scope: Some("code".to_string()),
        role: "researcher".to_string(),
        persona: "researcher".to_string(),
        model: "inkling2-mini".to_string(),
        thinking_level: "high".to_string(),
        read_only: true,
        status: "done".to_string(),
        step: 3,
        max_steps: 8,
        elapsed_ms: 2100,
        tir_hops: 5,
        tool_calls: 2,
        last_activity: "completed".to_string(),
        prompt: "Audit subagent API".to_string(),
        prompt_preview: "Audit subagent API".to_string(),
        summary: "All endpoints verified.".to_string(),
        steering_count: 1,
        created_at: "2026-12-04T00:00:00Z".to_string(),
        updated_at: "2026-12-04T00:00:02Z".to_string(),
    };
    let ev = modesty_core::SubagentTraceEvent {
        seq: 1,
        ts: "2026-12-04T00:00:01Z".to_string(),
        kind: "steer".to_string(),
        label: "Steered by human".to_string(),
        detail: "focus on routes".to_string(),
        ok: Some(true),
        elapsed_ms: 800,
    };
    rt.sessions
        .save_subagent_run(&seeded, &[ev], &[])
        .await
        .unwrap();

    let app = build_router(rt.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let base = format!("http://{addr}");

    // 1. GET /api/subagents?session_id=sess-xyz
    let list: Value = client
        .get(format!("{base}/api/subagents?session_id=sess-xyz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["ok"], true);
    assert_eq!(list["subagents"].as_array().unwrap().len(), 1);
    assert_eq!(list["subagents"][0]["id"], "sub-seed0001");
    assert_eq!(list["summary"]["done"], 1);

    // 2. GET /api/subagents/sub-seed0001
    let detail: Value = client
        .get(format!("{base}/api/subagents/sub-seed0001"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["ok"], true);
    assert_eq!(detail["subagent"]["summary"], "All endpoints verified.");
    assert_eq!(detail["events"].as_array().unwrap().len(), 1);
    assert_eq!(detail["events"][0]["kind"], "steer");

    // 3. GET /api/subagents/missing -> 404
    let missing = client
        .get(format!("{base}/api/subagents/sub-missing"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // 4. POST /api/subagents/spawn rejects empty prompt with 400
    let bad_spawn = client
        .post(format!("{base}/api/subagents/spawn"))
        .json(&json!({ "session_id": "sess-xyz", "role": "coder", "prompt": "   " }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_spawn.status(), StatusCode::BAD_REQUEST);

    // 5. GET /api/status includes subagent counts
    let status: Value = client
        .get(format!("{base}/api/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(status.get("active_subagents").is_some());
    assert_eq!(status["subagents"]["total"], 1);

    // 6. GET /api/preview-panels returns clean JSON registry & strip_token_from_query strips token
    let panels: Value = client
        .get(format!("{base}/api/preview-panels"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(panels["ok"], true);
    assert!(panels["build_watch"].is_object());
    assert_eq!(
        strip_token_from_query(Some("token=secret123&since=42")),
        "?since=42"
    );
    assert_eq!(strip_token_from_query(Some("token=secret123")), "");

    // 7. GET /api/build-watch strips ?token= on 307 redirect and sets nosniff
    let no_redir = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let redir = no_redir
        .get(format!("{base}/api/build-watch?token=abc&view=build"))
        .send()
        .await
        .unwrap();
    assert_eq!(redir.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        redir
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/api/build-watch/?view=build")
    );
    assert_eq!(
        redir
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn sanitize_telegram_text_redacts_bot_token() {
    let raw = "error sending request for url (https://api.telegram.org/bot123456:SECRET_TOKEN_XYZ/getUpdates?timeout=30)";
    let clean = sanitize_telegram_text(raw);
    assert!(!clean.contains("123456:SECRET_TOKEN_XYZ"));
    assert!(clean.contains("api.telegram.org/bot[REDACTED]/getUpdates?timeout=30"));
}

#[test]
fn constant_time_eq_handles_equal_unequal_and_different_lengths() {
    assert!(constant_time_eq(b"secret-token-123", b"secret-token-123"));
    assert!(constant_time_eq(b"", b""));
    assert!(!constant_time_eq(b"secret-token-123", b"secret-token-124"));
    assert!(!constant_time_eq(b"short", b"much-longer-token"));
    assert!(!constant_time_eq(b"", b"a"));
}

#[test]
fn build_watch_url_query_and_path_hardening() {
    assert_eq!(
        parse_loopback_build_watch_url("http://127.0.0.1:8777/"),
        Some("http://127.0.0.1:8777".to_string())
    );
    assert_eq!(
        parse_loopback_build_watch_url("http://localhost:9000"),
        Some("http://localhost:9000".to_string())
    );
    assert_eq!(
        parse_loopback_build_watch_url("http://[::1]:8777"),
        Some("http://[::1]:8777".to_string())
    );
    // Reject userinfo tricks, non-loopback hosts, and non-http schemes
    assert_eq!(
        parse_loopback_build_watch_url("http://127.0.0.1:8777@evil.example"),
        None
    );
    assert_eq!(
        parse_loopback_build_watch_url("http://evil.example:8777"),
        None
    );
    assert_eq!(
        parse_loopback_build_watch_url("https://127.0.0.1:8777"),
        None
    );

    assert_eq!(
        normalize_build_watch_rel_path("../../etc/passwd"),
        "etc/passwd"
    );
    assert_eq!(
        normalize_build_watch_rel_path("/p/../api/draft"),
        "api/draft"
    );
    assert_eq!(strip_token_from_query(Some("TOKEN=sec&foo=1")), "?foo=1");
    assert_eq!(strip_token_from_query(Some("Token=sec")), "");
    assert_eq!(
        extract_query_token(Some("a=1&token=abc%2B123%2Fxyz%3D&b=2")),
        Some("abc+123/xyz=".to_string())
    );
}

#[tokio::test]
async fn telegram_photo_rejected_for_non_allowlisted_user() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let mock_app = Router::new().fallback(move || {
        let hits_srv = hits_srv.clone();
        async move {
            hits_srv.fetch_add(1, Ordering::SeqCst);
            (StatusCode::OK, Json(json!({"ok": true})))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let tmp = std::env::temp_dir().join(format!("modesty-tg-sec-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");
    let allowed = vec![111_222_333i64];
    let mut sessions = HashMap::new();
    let mut modes = HashMap::new();

    // Unauthorized chat_id tries `/photo` — MUST be ignored with zero Telegram API calls
    let upd = json!({
        "message": {
            "chat": { "id": 999_888_777i64 },
            "text": "/photo /etc/passwd"
        }
    });
    handle_telegram_update(
        &client,
        &base,
        &rt,
        &allowed,
        &mut sessions,
        &mut modes,
        &upd,
    )
    .await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "non-allowlisted user must never invoke /photo or trigger Telegram API calls"
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn security_hardening_csrf_dns_rebinding_xml_logout_and_fcm() {
    // MOD-24: DEFAULT_PUBLIC_HOST ships empty; tests pin the host they exercise.
    std::env::set_var("MODESTY_PUBLIC_HOST", "modesty.onyxisystems.com");
    let tmp = std::env::temp_dir().join(format!("modesty-hardening-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    let work_dir = tmp.join("workspace");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::write(data_dir.join("gateway_token"), "tok+secret/42\n").unwrap();
    std::fs::write(
        data_dir.join("pairing_url"),
        "https://modesty.onyxisystems.com\n",
    )
    .unwrap();
    std::fs::write(
        work_dir.join("payload.xml"),
        "<x:script xmlns:x=\"http://www.w3.org/1999/xhtml\">alert(1)</x:script>",
    )
    .unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: work_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = format!("http://{addr}");

    // 1. Origin: null rejected on public host (cookie auth & even Electron UA)
    let null_pub = client
        .post(format!("{base}/api/sessions"))
        .header("Host", "modesty.onyxisystems.com")
        .header("Cookie", "modesty_session=tok+secret/42")
        .header("Origin", "null")
        .header("User-Agent", "Mozilla/5.0 Electron/32.0.0")
        .send()
        .await
        .unwrap();
    assert_eq!(null_pub.status(), StatusCode::FORBIDDEN);

    // 2. Origin: null allowed on public host ONLY with valid Authorization: Bearer
    let null_pub_bearer = client
        .post(format!("{base}/api/sessions"))
        .header("Host", "modesty.onyxisystems.com")
        .header("Authorization", "Bearer tok+secret/42")
        .header("Origin", "null")
        .send()
        .await
        .unwrap();
    assert_eq!(null_pub_bearer.status(), StatusCode::OK);

    // 3. Origin: null on loopback requires Electron UA (or valid Bearer)
    let null_local_browser = client
        .post(format!("{base}/api/sessions"))
        .header("Origin", "null")
        .header("User-Agent", "Mozilla/5.0 Safari/605.1.15")
        .send()
        .await
        .unwrap();
    assert_eq!(null_local_browser.status(), StatusCode::FORBIDDEN);

    let null_local_electron = client
        .post(format!("{base}/api/sessions"))
        .header("Origin", "null")
        .header("User-Agent", "Mozilla/5.0 Electron/32.0.0")
        .send()
        .await
        .unwrap();
    assert_eq!(null_local_electron.status(), StatusCode::OK);

    // 4. Arbitrary *.ts.net origin rejected
    let evil_ts = client
        .post(format!("{base}/api/sessions"))
        .header("Origin", "https://evil.ts.net")
        .send()
        .await
        .unwrap();
    assert_eq!(evil_ts.status(), StatusCode::FORBIDDEN);

    // 5. DNS rebinding Host header rejected with 403
    let rebind = client
        .get(format!("{base}/api/pairing"))
        .header("Host", "rebind.attacker.example:8790")
        .send()
        .await
        .unwrap();
    assert_eq!(rebind.status(), StatusCode::FORBIDDEN);

    // 6. /api/pairing and /api/pairing.svg send Cache-Control: no-store + security headers
    let pairing = client
        .get(format!("{base}/api/pairing"))
        .send()
        .await
        .unwrap();
    assert_eq!(pairing.status(), StatusCode::OK);
    assert_eq!(
        pairing
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        pairing
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        pairing
            .headers()
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    assert_eq!(
        pairing
            .headers()
            .get(header::X_FRAME_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("SAMEORIGIN")
    );

    let pairing_svg = client
        .get(format!("{base}/api/pairing.svg"))
        .send()
        .await
        .unwrap();
    assert_eq!(pairing_svg.status(), StatusCode::OK);
    assert_eq!(
        pairing_svg
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // 7. .xml file served with sandbox CSP (without 'self'), nosniff, and attachment disposition
    let xml_resp = client
        .get(format!("{base}/api/file"))
        .query(&[(
            "path",
            work_dir.join("payload.xml").to_string_lossy().as_ref(),
        )])
        .send()
        .await
        .unwrap();
    assert_eq!(xml_resp.status(), StatusCode::OK);
    let xml_csp = xml_resp
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        xml_csp.contains("sandbox allow-scripts"),
        "xml missing sandbox CSP: {xml_csp}"
    );
    assert!(
        !xml_csp.contains("'self'"),
        "sandbox CSP must not use 'self': {xml_csp}"
    );
    let xml_disp = xml_resp
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        xml_disp.starts_with("attachment;"),
        "xml must use attachment disposition: {xml_disp}"
    );

    // 8. Percent-encoded ?token= bootstrap works on public host & POST /api/auth/logout clears cookie
    let pct_boot = client
        .get(format!("{base}/?token=tok%2Bsecret%2F42"))
        .header("Host", "modesty.onyxisystems.com")
        .send()
        .await
        .unwrap();
    assert_eq!(pct_boot.status(), StatusCode::FOUND);

    let logout = client
        .post(format!("{base}/api/auth/logout"))
        .header("Host", "modesty.onyxisystems.com")
        .header("Origin", "https://modesty.onyxisystems.com")
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::OK);
    let logout_cookie = logout
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(logout_cookie.contains("modesty_session=;"));
    assert!(logout_cookie.contains("Max-Age=0"));

    // 9. POST /api/push/register accepts Android FCM tokens with platform="fcm"
    let fcm_tok = "fcm_token_example_0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ:APA91bHun4MxP5egoKMwt2KZFBaFUH-1RYqx";
    let fcm_resp = client
        .post(format!("{base}/api/push/register"))
        .json(&json!({ "token": fcm_tok, "platform": "fcm" }))
        .send()
        .await
        .unwrap();
    assert_eq!(fcm_resp.status(), StatusCode::OK);
    let fcm_body: Value = fcm_resp.json().await.unwrap();
    assert_eq!(fcm_body["ok"], true);
    assert_eq!(fcm_body["platform"], "fcm");

    // 10. Auth failure rate limiting triggers 429 Too Many Requests after burst
    for _ in 0..AUTH_RATE_PER_KEY_MAX {
        let r = client
            .post(format!("{base}/api/auth/login"))
            .header("Host", "modesty.onyxisystems.com")
            .header("Origin", "https://modesty.onyxisystems.com")
            .header("X-Forwarded-For", "203.0.113.99")
            .json(&json!({ "token": "wrong-token" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let limited = client
        .post(format!("{base}/api/auth/login"))
        .header("Host", "modesty.onyxisystems.com")
        .header("Origin", "https://modesty.onyxisystems.com")
        .header("X-Forwarded-For", "203.0.113.99")
        .json(&json!({ "token": "wrong-token" }))
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);

    // 11. Build Watch HTML response sets nosniff + sandbox CSP (even when offline)
    let bw_html = client
        .get(format!("{base}/api/build-watch/"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        bw_html
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let bw_csp = bw_html
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        bw_csp.contains("sandbox allow-scripts allow-forms"),
        "Build Watch missing sandbox CSP: {bw_csp}"
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn extract_title_tag_handles_unicode_expanding_lowercase_and_trailing_dot_host() {
    // Turkish capital I with dot (`İ`, 2 bytes -> lowercase `i\u{0307}`, 3 bytes)
    // must NOT panic on byte-offset slicing!
    let html = "<html><head><TITLE>İstanbul Report</TITLE></head><body>İ</body></html>";
    assert_eq!(extract_title_tag(html).as_deref(), Some("İstanbul Report"));

    // Trailing DNS root dot must still normalize to the public host name
    assert_eq!(
        normalize_host("modesty.onyxisystems.com.:443"),
        "modesty.onyxisystems.com"
    );
    let mut h = HeaderMap::new();
    h.insert(
        header::HOST,
        HeaderValue::from_static("modesty.onyxisystems.com.:443"),
    );
    assert!(is_public_host(&h));
}

#[test]
fn openai_scope_and_persona_resolution_for_kindle_journal() {
    let tmp = std::env::temp_dir().join(format!("modesty-journal-gw-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&tmp, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();

    // Explicit headers resolve cleanly
    let mut h = HeaderMap::new();
    h.insert("x-modesty-scope", HeaderValue::from_static("personal"));
    h.insert("x-modesty-persona", HeaderValue::from_static("journal"));
    let (sc, ps) = resolve_openai_scope_and_persona(&h, "kindle-direct-abc", &rt).unwrap();
    assert_eq!(sc.as_deref(), Some("personal"));
    assert_eq!(ps.as_deref(), Some("journal"));

    // Defense-in-depth: kindle-journal-* session key auto-pins personal + journal
    let empty = HeaderMap::new();
    let (sc2, ps2) = resolve_openai_scope_and_persona(&empty, "kindle-journal-daily", &rt).unwrap();
    assert_eq!(sc2.as_deref(), Some("personal"));
    assert_eq!(ps2.as_deref(), Some("journal"));

    // Unknown scope or persona fails closed with 400
    let mut bad = HeaderMap::new();
    bad.insert(
        "x-modesty-scope",
        HeaderValue::from_static("nonexistent-scope"),
    );
    let err = resolve_openai_scope_and_persona(&bad, "s1", &rt).unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);

    let mut bad_p = HeaderMap::new();
    bad_p.insert(
        "x-modesty-persona",
        HeaderValue::from_static("nonexistent-persona"),
    );
    let err_p = resolve_openai_scope_and_persona(&bad_p, "s1", &rt).unwrap_err();
    assert_eq!(err_p.0, StatusCode::BAD_REQUEST);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn discord_mention_filter_and_strip() {
    let bot_id = "1579348775099695184";
    let roles = vec!["1579350784007479389".to_string()];

    let plain = json!({"content": "normal team chat", "mentions": [], "mention_roles": []});
    assert!(!discord_message_tags_bot(&plain, bot_id, &roles));

    let user_ping = json!({
        "content": "<@1579348775099695184> systems test",
        "mentions": [{"id": bot_id}],
        "mention_roles": []
    });
    assert!(discord_message_tags_bot(&user_ping, bot_id, &roles));
    assert_eq!(
        strip_discord_bot_mentions(user_ping["content"].as_str().unwrap(), bot_id, &roles),
        "systems test"
    );

    let role_ping = json!({
        "content": "Hey <@&1579350784007479389>",
        "mentions": [],
        "mention_roles": ["1579350784007479389"]
    });
    assert!(discord_message_tags_bot(&role_ping, bot_id, &roles));
    assert_eq!(
        strip_discord_bot_mentions(role_ping["content"].as_str().unwrap(), bot_id, &roles),
        "Hey"
    );

    let reply_to_bot = json!({
        "content": "thanks",
        "mentions": [],
        "mention_roles": [],
        "referenced_message": {"author": {"id": bot_id}}
    });
    assert!(discord_message_tags_bot(&reply_to_bot, bot_id, &roles));
}

#[tokio::test]
async fn api_sessions_records_returns_and_persists_origin() {
    let tmp = std::env::temp_dir().join(format!("modesty-sess-origin-{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let cfg = ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Empty POST creates session with no origin (null in list, omitted in create response)
    let r_empty: Value = client
        .post(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_empty = r_empty["id"].as_str().unwrap().to_string();
    assert!(r_empty.get("origin").is_none());

    // 2. X-Modesty-Client header sets origin
    let r_hdr: Value = client
        .post(format!("{base}/api/sessions"))
        .header("X-Modesty-Client", "Jeff-B")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_hdr = r_hdr["id"].as_str().unwrap().to_string();
    assert_eq!(r_hdr["origin"].as_str(), Some("Jeff-B"));

    // 3. JSON body supports UTF-8 hostnames (e.g. macOS/iOS smart apostrophe)
    let r_body: Value = client
        .post(format!("{base}/api/sessions"))
        .json(&json!({"origin": "Jeff\u{2019}s iPhone"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_body = r_body["id"].as_str().unwrap().to_string();
    assert_eq!(r_body["origin"].as_str(), Some("Jeff\u{2019}s iPhone"));

    // 4. Non-empty body origin takes precedence over X-Modesty-Client header
    let r_both: Value = client
        .post(format!("{base}/api/sessions"))
        .header("X-Modesty-Client", "header-host")
        .json(&json!({"origin": "body-host"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_both = r_both["id"].as_str().unwrap().to_string();
    assert_eq!(r_both["origin"].as_str(), Some("body-host"));

    // 5. Whitespace-only body origin falls back to X-Modesty-Client header
    let r_fallback: Value = client
        .post(format!("{base}/api/sessions"))
        .header("X-Modesty-Client", "fallback-host")
        .json(&json!({"origin": "   "}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_fallback = r_fallback["id"].as_str().unwrap().to_string();
    assert_eq!(r_fallback["origin"].as_str(), Some("fallback-host"));

    // 6. Malformed non-empty JSON no longer fails with 400: the body
    // is treated as an empty create request (the pre-origin handler
    // ignored bodies entirely), so origin falls back to the header.
    let r_bad: Value = client
        .post(format!("{base}/api/sessions"))
        .header("Content-Type", "application/json")
        .header("X-Modesty-Client", "lenient-host")
        .body("{not-json")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id_bad = r_bad["id"].as_str().unwrap().to_string();
    assert_eq!(r_bad["origin"].as_str(), Some("lenient-host"));

    // 7. GET /api/sessions returns each session's origin accurately
    let list: Vec<SessionSummary> = client
        .get(format!("{base}/api/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let origin_of = |id: &str| list.iter().find(|s| s.id == id).unwrap().origin.clone();
    assert_eq!(origin_of(&id_empty), None);
    assert_eq!(origin_of(&id_hdr).as_deref(), Some("Jeff-B"));
    assert_eq!(origin_of(&id_body).as_deref(), Some("Jeff\u{2019}s iPhone"));
    assert_eq!(origin_of(&id_both).as_deref(), Some("body-host"));
    assert_eq!(origin_of(&id_fallback).as_deref(), Some("fallback-host"));
    assert_eq!(origin_of(&id_bad).as_deref(), Some("lenient-host"));

    // 8. Survives runtime restart (re-read from sessions.db on disk)
    server.abort();
    let store = modesty_core::SessionStore::open(&data_dir.join("sessions.db")).unwrap();
    let reloaded = store.list_sessions().await.unwrap();
    let persisted_of = |id: &str| reloaded.iter().find(|s| s.id == id).unwrap().origin.clone();
    assert_eq!(persisted_of(&id_empty), None);
    assert_eq!(persisted_of(&id_hdr).as_deref(), Some("Jeff-B"));
    assert_eq!(
        persisted_of(&id_body).as_deref(),
        Some("Jeff\u{2019}s iPhone")
    );

    drop(store);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn updates_upload_check_and_download_roundtrip() {
    let tmp = std::env::temp_dir().join(format!("modesty_upd_gw_{}", uuid::Uuid::new_v4()));
    let data_dir = tmp.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();

    let cfg = modesty_core::ModestyConfig {
        data_dir: data_dir.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::open_or_create_auto(&data_dir, None).unwrap();
    let rt = ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // 1. Empty manifest check returns update_available = false
    let empty_check: serde_json::Value = client
        .get(format!(
            "{base}/api/updates/check?platform=android&current_version=0.6.5&current_code=14"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty_check["ok"], true);
    assert_eq!(empty_check["update_available"], false);

    // 2. Upload an APK artifact via PUT /api/updates/upload/...
    let payload = b"modesty-apk-test-bytes-v0.6.6";
    let up_resp = client
        .put(format!(
            "{base}/api/updates/upload/android/0.6.6/modesty-0.6.6.apk?channel=stable&version_code=15&notes=Self-updater"
        ))
        .body(payload.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(up_resp.status(), StatusCode::OK);
    let up_json: serde_json::Value = up_resp.json().await.unwrap();
    let expected_sha = up_json["release"]["sha256"].as_str().unwrap().to_string();
    assert_eq!(expected_sha.len(), 64);

    // 3. Check returns update_available = true with download_path
    let check_json: serde_json::Value = client
        .get(format!(
            "{base}/api/updates/check?platform=android&current_version=0.6.5&current_code=14"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(check_json["update_available"], true);
    let dl_path = check_json["latest"]["download_path"].as_str().unwrap();
    assert_eq!(
        dl_path,
        "/api/updates/download/android/0.6.6/modesty-0.6.6.apk"
    );

    // 4. Download returns exact bytes and X-Modesty-Sha256 header
    let dl_resp = client.get(format!("{base}{dl_path}")).send().await.unwrap();
    assert_eq!(dl_resp.status(), StatusCode::OK);
    assert_eq!(
        dl_resp
            .headers()
            .get("x-modesty-sha256")
            .and_then(|v| v.to_str().ok()),
        Some(expected_sha.as_str())
    );
    let downloaded = dl_resp.bytes().await.unwrap();
    assert_eq!(downloaded.as_ref(), payload);

    // 5. Unregistered filename returns 404
    let missing = client
        .get(format!(
            "{base}/api/updates/download/android/0.6.6/not-registered.apk"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // 6. URL-only publish for iOS TestFlight
    let ios_pub = client
        .post(format!("{base}/api/updates/publish"))
        .json(&serde_json::json!({
            "platform": "ios",
            "version": "0.6.6",
            "version_code": 201,
            "channel": "stable",
            "install_url": "https://testflight.apple.com/join/modesty",
            "release_notes": "iOS update banner"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ios_pub.status(), StatusCode::OK);

    let ios_check: serde_json::Value = client
        .get(format!(
            "{base}/api/updates/check?platform=ios&current_version=0.6.5&current_code=200"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ios_check["update_available"], true);
    assert_eq!(
        ios_check["latest"]["install_url"].as_str(),
        Some("https://testflight.apple.com/join/modesty")
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn senses_endpoint_and_settings_live_update() {
    let tmp = std::env::temp_dir().join(format!(
        "modesty-gw-senses-test-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&tmp).unwrap();

    let mut cfg = ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        base_url: "http://127.0.0.1:1/v1".to_string(),
        ..Default::default()
    };
    cfg.proprioception.hardware = false;
    let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory()).unwrap();
    let app = build_router(Arc::clone(&rt));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let resp: Value = client
        .get(format!("{base}/api/senses"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resp["chronoception"]["enabled"], true);
    assert_eq!(resp["proprioception"]["enabled"], true);
    assert!(resp["summary"]
        .as_str()
        .unwrap_or("")
        .contains("Host status report."));

    // Update chronoception & proprioception live via POST /api/settings
    let save_resp = client
        .post(format!("{base}/api/settings"))
        .json(&json!({
            "chronoception": {
                "enabled": true,
                "clock": false,
                "gap_report_seconds": 900,
                "max_chars": 350,
                "pin_in_prefix": true
            },
            "proprioception": {
                "enabled": true,
                "heartbeat": "off",
                "hardware": false,
                "firewall_enabled": true
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(save_resp.status(), StatusCode::OK);

    let after: Value = client
        .get(format!("{base}/api/senses"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after["chronoception"]["clock"], false);
    assert_eq!(after["chronoception"]["gap_report_seconds"], 900);
    assert_eq!(after["proprioception"]["heartbeat"], "off");

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}


#[tokio::test]
async fn sites_api_pin_update_list_delete_and_guard_funnel() {
    let tmp = std::env::temp_dir().join(format!("modesty-sites-api-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg = modesty_core::ModestyConfig {
        data_dir: tmp.to_string_lossy().to_string(),
        cwd: tmp.to_string_lossy().to_string(),
        ..Default::default()
    };
    let vault = modesty_secrets::SecretVault::in_memory();
    let rt = modesty_core::ModestyRuntime::init(cfg, vault).unwrap();
    let app = build_router(rt);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let created = client
        .post(format!("{base}/api/sites"))
        .json(&serde_json::json!({
            "slug": "shatner-groceries",
            "name": "SHATNER Groceries",
            "kind": "external",
            "external_url": "https://shatner.tail3bf242.ts.net:8463",
            "pinned": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::OK);
    let body: serde_json::Value = created.json().await.unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(
        body["site"]["url"].as_str(),
        Some("https://shatner.tail3bf242.ts.net:8463")
    );

    let list: serde_json::Value = client
        .get(format!("{base}/api/sites"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["ok"], true);
    assert!(list["sites"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == "shatner-groceries"));

    let patched = client
        .patch(format!("{base}/api/sites/shatner-groceries"))
        .json(&serde_json::json!({
            "name": "Weekly Groceries",
            "description": "Kroger haul tracker"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(patched.status(), StatusCode::OK);
    let pbody: serde_json::Value = patched.json().await.unwrap();
    assert_eq!(pbody["site"]["name"].as_str(), Some("Weekly Groceries"));

    let bad_funnel = client
        .post(format!("{base}/api/sites"))
        .json(&serde_json::json!({
            "slug": "unsafe-funnel",
            "html": "<h1>hi</h1>",
            "https_port": 8443,
            "exposure": "funnel",
            "confirm_funnel": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_funnel.status(), StatusCode::BAD_REQUEST);

    let del = client
        .delete(format!("{base}/api/sites/shatner-groceries"))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);

    server.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}
