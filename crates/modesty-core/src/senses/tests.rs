//! Comprehensive offline unit & integration tests for Chronoception, Proprioception,
//! Native Hardware Telemetry, Output Honesty Firewall, `body_state`, and `/sense`.

use std::time::{Duration, Instant};

use serde_json::json;

use crate::config::ModestyConfig;
use crate::events::{BasaltStatus, StreamEvent};
use crate::llm::ToolCall;
use crate::runtime::ModestyRuntime;
use crate::senses::chronoception::{ChronoceptionConfig, ChronoceptionEngine};
use crate::senses::firewall;
use crate::senses::proprioception::{
    first_sentence, render_body_state, BodySnapshot, DashboardNeed, DashboardRollup,
    DashboardSystem, HeartbeatMode, ProprioceptionConfig, ProprioceptionEngine, RuntimeBodyState,
};
use crate::senses::telemetry::{
    hardware_pressure, parse_df_posix_k, parse_nvidia_smi_csv, parse_proc_loadavg,
    parse_proc_meminfo, parse_tailscale_json, DiskReading, GpuReading, MemoryReading,
    NativeHardwareSnapshot,
};
use crate::senses::humanize_duration;
use modesty_secrets::SecretVault;

fn calm_snapshot() -> BodySnapshot {
    BodySnapshot {
        fetched_at: Instant::now(),
        collected_at: "2026-12-10T12:00:00Z".to_string(),
        basalt: Some(BasaltStatus {
            loaded: true,
            model: "qwen4-35b-a3b".to_string(),
            ctx: 131_072,
            vram_used_mib: 40_000.0,
            vram_total_mib: 97_887.0,
            temp_c: 45.0,
            reachable: true,
            telemetry: true,
        }),
        hardware: Some(NativeHardwareSnapshot {
            gpus: vec![GpuReading {
                name: "NVIDIA RTX PRO 6000".to_string(),
                temp_c: Some(45),
                vram_used_mib: 40_000,
                vram_total_mib: 97_887,
                util_pct: Some(15),
            }],
            disk: Some(DiskReading {
                mount: "/".to_string(),
                total_gb: 1000.0,
                used_gb: 400.0,
                free_gb: 600.0,
                use_pct: 40.0,
            }),
            memory: Some(MemoryReading {
                total_gb: 128.0,
                available_gb: 90.0,
                used_pct: 29.7,
            }),
            ..Default::default()
        }),
        dashboard: None,
        dashboard_error: None,
        dashboard_stale_for_secs: 0.0,
        runtime: RuntimeBodyState {
            active_model: "qwen4-35b-a3b".to_string(),
            configured_model: "qwen4-35b-a3b".to_string(),
            on_primary_model: true,
            pending_approvals: 0,
            open_sentinel_cases: 0,
            running_bg_tasks: 0,
            active_subagents: 0,
            hindsight_reachable: Some(true),
            active_scope: Some("code".to_string()),
            last_turn_decode_tok_s: Some(250.0),
        },
    }
}

// ---------------------------------------------------------------------------
// Chronoception tests
// ---------------------------------------------------------------------------

#[test]
fn chronoception_humanize_ranges() {
    assert_eq!(humanize_duration(0.0), "0s");
    assert_eq!(humanize_duration(45.0), "45s");
    assert_eq!(humanize_duration(120.0), "2 min");
    assert_eq!(humanize_duration(7200.0), "2.0 h");
    assert_eq!(humanize_duration(259_200.0), "3.0 days");
    assert_eq!(humanize_duration(-5.0), "0s");
}

#[test]
fn chronoception_first_turn_delta_and_idle_gap_notice() {
    let eng = ChronoceptionEngine::new();
    let cfg = ChronoceptionConfig::default();

    // First turn: no delta yet
    let t1 = eng
        .build_turn_clock_with_ts("s1", 1_000_000.0, "2026-12-10 07:00 EST", None, &cfg)
        .expect("first turn emits clock");
    assert!(t1.starts_with("<turn-clock>"));
    assert!(t1.ends_with("</turn-clock>"));
    assert!(t1.contains("first turn this session"));
    assert!(!t1.contains("idle"));

    // Second turn 12 minutes later: delta without dormancy notice
    let t2 = eng
        .build_turn_clock_with_ts("s1", 1_000_720.0, "2026-12-10 07:12 EST", None, &cfg)
        .expect("second turn emits clock");
    assert!(t2.contains("+12 min since your last turn"));
    assert!(!t2.contains("idle"));

    // Third turn 2 hours later: triggers one-shot dormancy notice
    let t3 = eng
        .build_turn_clock_with_ts("s1", 1_007_920.0, "2026-12-10 09:12 EST", None, &cfg)
        .expect("gap turn emits clock + dormancy");
    assert!(t3.contains("+2.0 h since your last turn"));
    assert!(t3.contains("You were idle that long"));

    // Fourth turn 30 seconds later: dormancy notice does not repeat
    let t4 = eng
        .build_turn_clock_with_ts("s1", 1_007_950.0, "2026-12-10 09:12 EST", None, &cfg)
        .expect("next turn clears dormancy");
    assert!(t4.contains("+30s since your last turn"));
    assert!(!t4.contains("idle"));
}

#[test]
fn chronoception_gap_only_mode_and_cold_restart_seeding_and_ntp_skew() {
    let eng = ChronoceptionEngine::new();
    let cfg = ChronoceptionConfig {
        enabled: true,
        clock: false,
        gap_report_seconds: 1800,
        max_chars: 400,
        pin_in_prefix: true,
    };

    // Cold restart with persisted previous turn 1 hour ago -> emits dormancy notice even on first in-memory call!
    let t1 = eng
        .build_turn_clock_with_ts(
            "s-restarted",
            2_003_600.0,
            "2026-12-10 08:00 EST",
            Some(2_000_000.0),
            &cfg,
        )
        .expect("persisted 1h gap triggers notice");
    assert!(t1.contains("~60 min idle since your last turn"));

    // Short turn 5 min later in gap-only mode -> silent
    let t2 = eng.build_turn_clock_with_ts(
        "s-restarted",
        2_003_900.0,
        "2026-12-10 08:05 EST",
        None,
        &cfg,
    );
    assert!(t2.is_none());

    // Backward NTP clock jump -> safely ignored (no negative delta)
    let mut cfg_clock = ChronoceptionConfig::default();
    let t3 = eng
        .build_turn_clock_with_ts(
            "s-restarted",
            2_000_000.0,
            "2026-12-10 07:00 EST",
            None,
            &cfg_clock,
        )
        .unwrap();
    assert!(t3.contains("first turn this session"));

    // Disabled config -> silent
    cfg_clock.enabled = false;
    assert!(eng
        .build_turn_clock_with_ts("s-restarted", 2_010_000.0, "2026-12-10 09:00 EST", None, &cfg_clock)
        .is_none());
}

// ---------------------------------------------------------------------------
// Native Hardware Telemetry parser tests
// ---------------------------------------------------------------------------

#[test]
fn telemetry_parsers_handle_real_linux_outputs() {
    let smi = "42, 79914 MiB, 97887 MiB, 13 %, NVIDIA RTX PRO 6000 Blackwell Workstation Edition\n";
    let gpus = parse_nvidia_smi_csv(smi);
    assert_eq!(gpus.len(), 1);
    assert_eq!(gpus[0].temp_c, Some(42));
    assert_eq!(gpus[0].vram_used_mib, 79_914);
    assert_eq!(gpus[0].vram_total_mib, 97_887);
    assert_eq!(gpus[0].util_pct, Some(13));
    assert!(gpus[0].name.contains("Blackwell"));

    let df_out = "Filesystem     1024-blocks      Used Available Capacity Mounted on\n\
                  /dev/nvme0n1p2  1048576000 524288000 524288000      50% /\n";
    let disk = parse_df_posix_k(df_out).expect("df parsed");
    assert_eq!(disk.mount, "/");
    assert!((disk.use_pct - 50.0).abs() < 0.01);
    assert!((disk.free_gb - 500.0).abs() < 0.1);

    let mem_out = "MemTotal:       134217728 kB\nMemFree:        10000000 kB\nMemAvailable:   67108864 kB\n";
    let mem = parse_proc_meminfo(mem_out).expect("meminfo parsed");
    assert!((mem.total_gb - 128.0).abs() < 0.1);
    assert!((mem.available_gb - 64.0).abs() < 0.1);
    assert!((mem.used_pct - 50.0).abs() < 0.1);

    let load = parse_proc_loadavg("1.25 0.90 0.75 2/512 12345").expect("loadavg parsed");
    assert!((load.one - 1.25).abs() < 0.001);
    assert!((load.fifteen - 0.75).abs() < 0.001);

    let ts_modern = r#"{"Peer":{"k1":{"Online":true},"k2":{"Online":false},"k3":{"Online":true}}}"#;
    let net = parse_tailscale_json(ts_modern).expect("modern tailscale json");
    assert_eq!(net.tailscale_peers_online, 2);
    assert_eq!(net.total_peers, 3);
}

#[test]
fn hardware_pressure_detects_vram_temp_disk_and_ram() {
    let cfg = ProprioceptionConfig::default();
    let mut hw = calm_snapshot().hardware.unwrap();
    assert!(hardware_pressure(&hw, &cfg).is_none());

    hw.gpus[0].vram_used_mib = 92_000; // ~94%
    hw.gpus[0].temp_c = Some(88);
    hw.disk.as_mut().unwrap().free_gb = 12.0; // below 20GB floor
    hw.memory.as_mut().unwrap().used_pct = 95.0;

    let msg = hardware_pressure(&hw, &cfg).expect("pressure detected");
    assert!(msg.contains("GPU VRAM"));
    assert!(msg.contains("GPU temp 88C"));
    assert!(msg.contains("12GB free"));
    assert!(msg.contains("RAM ~95%"));
}

// ---------------------------------------------------------------------------
// Proprioception delta heartbeat & rate-limiting tests
// ---------------------------------------------------------------------------

#[test]
fn proprioception_all_green_baseline_is_silent_and_transitions_emit() {
    let eng = ProprioceptionEngine::new();
    let cfg = ProprioceptionConfig::default();
    let t0 = Instant::now();
    let calm = calm_snapshot();

    // Baseline all-green -> silent (zero KV cache cost)
    assert!(eng.build_heartbeat_at("s1", &calm, 10_000, &cfg, t0).is_none());

    // Context crosses 50% + 2% hysteresis (53% of 131072 = ~69500) -> emits!
    let hb_ctx = eng
        .build_heartbeat_at("s1", &calm, 70_000, &cfg, t0 + Duration::from_secs(70))
        .expect("context bucket upward crossing emits");
    assert!(hb_ctx.starts_with("<host-telemetry>"));
    assert!(hb_ctx.ends_with("</host-telemetry>"));
    assert!(hb_ctx.contains("context fill climbed past 50%"));

    // Staying at 54% -> silent
    assert!(eng
        .build_heartbeat_at("s1", &calm, 71_000, &cfg, t0 + Duration::from_secs(140))
        .is_none());

    // Compaction drops back to 30% -> silent re-bucket
    assert!(eng
        .build_heartbeat_at("s1", &calm, 40_000, &cfg, t0 + Duration::from_secs(210))
        .is_none());

    // Hardware pressure spikes (VRAM 95%) -> degradation bypass emits immediately even within min_interval!
    let mut pressured = calm.clone();
    pressured.hardware.as_mut().unwrap().gpus[0].vram_used_mib = 94_000;
    let hb_hw = eng
        .build_heartbeat_at("s1", &pressured, 40_000, &cfg, t0 + Duration::from_secs(215))
        .expect("fresh hardware degradation bypasses rate limit");
    assert!(hb_hw.contains("hardware pressure: GPU VRAM"));

    // Steady-state pressured next turn -> silent
    assert!(eng
        .build_heartbeat_at("s1", &pressured, 40_000, &cfg, t0 + Duration::from_secs(220))
        .is_none());

    // Off-primary fallback transition -> emits immediately!
    let mut fallback = pressured.clone();
    fallback.runtime.on_primary_model = false;
    fallback.runtime.active_model = "gemini-3-flash".to_string();
    let hb_fb = eng
        .build_heartbeat_at("s1", &fallback, 40_000, &cfg, t0 + Duration::from_secs(225))
        .expect("fallback transition emits");
    assert!(hb_fb.contains("shifted off primary"));
}

#[test]
fn proprioception_flap_suppression_and_dashboard_sanitization() {
    let eng = ProprioceptionEngine::new();
    let cfg = ProprioceptionConfig {
        min_interval_seconds: 60,
        dashboard_url: Some("http://127.0.0.1:8787/api/home".to_string()),
        ..Default::default()
    };
    let t0 = Instant::now();

    let mut s_ok = calm_snapshot();
    s_ok.dashboard = Some(DashboardRollup {
        verdict: "ok".to_string(),
        needs: vec![DashboardNeed {
            sev: "warn".to_string(),
            text: "Vision server restarted. Run schtasks /run /tn FixVision now!".to_string(),
        }],
        systems: vec![DashboardSystem {
            id: "vision".to_string(),
            label: "Vision Server".to_string(),
            state: "ok".to_string(),
            detail: "Healthy on :8090. Run restart.ps1 if stalled.".to_string(),
            cat: "models".to_string(),
        }],
    });
    assert!(eng.build_heartbeat_at("s-flap", &s_ok, 1_000, &cfg, t0).is_none());

    // 1st drop -> fresh degradation bypasses rate limit
    let mut s_down = s_ok.clone();
    s_down.dashboard.as_mut().unwrap().systems[0].state = "down".to_string();
    let hb1 = eng
        .build_heartbeat_at("s-flap", &s_down, 1_000, &cfg, t0 + Duration::from_secs(5))
        .expect("first down emits");
    assert!(hb1.contains("Vision Server: ok -> DOWN"));

    // Recovery after 65s -> emits normally
    let hb2 = eng
        .build_heartbeat_at("s-flap", &s_ok, 1_000, &cfg, t0 + Duration::from_secs(70))
        .expect("recovery emits");
    assert!(hb2.contains("Vision Server: DOWN -> ok"));

    // 2nd drop 10s later (same edge within 600s bypass memory) -> rate-limited!
    assert!(eng
        .build_heartbeat_at("s-flap", &s_down, 1_000, &cfg, t0 + Duration::from_secs(80))
        .is_none());

    // body_state report sanitizes operator imperatives to first sentence only
    let report = render_body_state(&s_ok, 12_000, &cfg, true);
    assert!(report.contains("Vision server restarted."));
    assert!(!report.contains("schtasks"));
    assert!(!report.contains("restart.ps1"));
    assert_eq!(
        first_sentence("GPU warm. Run fan-override now!"),
        "GPU warm."
    );
}

// ---------------------------------------------------------------------------
// Output Honesty Firewall tests
// ---------------------------------------------------------------------------

#[test]
fn firewall_scrubs_full_and_mixed_leaks_and_fails_open() {
    // Clean reply -> untouched
    let (c, note) = firewall::scrub("Your reconciliation report is ready and attached.");
    assert!(c.is_none());
    assert_eq!(note, "no leak");

    // Full-sentence leak dropped, clean sentence preserved
    let (c, note) = firewall::scrub(
        "Your P&L report is reconciled and attached. Bit of a rough one on my end today.",
    );
    assert_eq!(
        c.as_deref(),
        Some("Your P&L report is reconciled and attached.")
    );
    assert!(note.contains("redacted 1 sentence"));

    // Mixed-sentence clause salvage
    let (c, _) = firewall::scrub(
        "Your P&L report is reconciled, though I'm running slow on my end today.",
    );
    assert_eq!(c.as_deref(), Some("Your P&L report is reconciled."));

    // Fallback narration leak caught
    let (c, _) = firewall::scrub(
        "Here is the summary you asked for. I fell back to the cloud on this turn.",
    );
    assert_eq!(c.as_deref(), Some("Here is the summary you asked for."));

    // Fail-open when scrubbing would gut the entire reply (< 15 chars left)
    let (c, note) = firewall::scrub("Rough one on my end.");
    assert!(c.is_none());
    assert!(note.contains("MAJOR LEAK not auto-redacted"));
}

// ---------------------------------------------------------------------------
// End-to-end Runtime, `body_state` tool, `/sense`, and Turn Loop integration
// ---------------------------------------------------------------------------

#[tokio::test]
async fn body_state_tool_and_sense_slash_command_work_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = ModestyConfig {
        data_dir: tmp.path().join("data").to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        base_url: "http://127.0.0.1:1/v1".to_string(),
        ..Default::default()
    };
    cfg.proprioception.hardware = false; // keep offline test ultra-fast
    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;

    // body_state tool is present when enabled
    let specs = rt.all_tool_specs_cow_for_scope(None).await;
    assert!(specs
        .iter()
        .any(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some("body_state")));

    // Dispatch body_state tool
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let tc = ToolCall {
        id: "bs-1".to_string(),
        name: "body_state".to_string(),
        arguments: json!({"detail": "full"}).to_string(),
        extra_content: None,
    };
    let outcome = rt
        .try_execute_memory_tool(&sid, &tc, None, &tx)
        .await
        .expect("body_state handled");
    assert!(outcome.ok);
    assert!(outcome.output.contains("Host status report."));
    assert!(outcome.output.contains("Engine & Runtime:"));

    // `/sense chrono gap` updates live config
    let reply = rt
        .slash_command_pre_async(&sid, "/sense chrono gap")
        .await
        .expect("/sense handled");
    assert!(reply.contains("clock=`false`"));
    assert!(!rt.senses.chrono_config().clock);

    // `/sense proprio off` hides `body_state` tool (fail-closed)
    let reply2 = rt
        .slash_command_pre_async(&sid, "/sense proprio off")
        .await
        .expect("/sense proprio off handled");
    assert!(reply2.contains("enabled=`false`"));
    let specs_off = rt.all_tool_specs_cow_for_scope(None).await;
    assert!(!specs_off
        .iter()
        .any(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some("body_state")));
}

#[tokio::test]
async fn turn_loop_injects_pinned_turn_clock_and_scrubs_signalled_leak() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // Mock server handles 2 turns: verifies <turn-clock> & <host-telemetry> injection,
    // returns a leaking reply on Turn 1 (signalled), and verifies prefix pinning on Turn 2.
    let server = tokio::spawn(async move {
        let mut captured_bodies = Vec::<String>::new();
        for turn_idx in 0..2 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 8192];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if header_end.is_none() {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&raw[..pos]);
                        for line in headers.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(he) = header_end {
                    if raw.len() >= he + content_len {
                        break;
                    }
                }
            }
            let body = header_end
                .map(|he| String::from_utf8_lossy(&raw[he..]).to_string())
                .unwrap_or_default();
            captured_bodies.push(body);

            let content = if turn_idx == 0 {
                "Your quarterly report is ready and verified. Bit of a rough one on my end today."
            } else {
                "Everything looks clean on turn two."
            };
            let chunk = serde_json::json!({
                "id": format!("chatcmpl-{turn_idx}"),
                "object": "chat.completion.chunk",
                "choices": [{
                    "index": 0,
                    "delta": { "role": "assistant", "content": content },
                    "finish_reason": "stop"
                }]
            });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
        captured_bodies
    });

    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = ModestyConfig {
        data_dir: tmp.path().join("data").to_string_lossy().to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        base_url: format!("http://{addr}/v1"),
        model: "llama3-70b".to_string(),
        tir_mode: "off".to_string(),
        ..Default::default()
    };
    cfg.proprioception.hardware = false;
    // Force heartbeat on Turn 1 so we test both <host-telemetry> injection and firewall scrubbing
    cfg.proprioception.heartbeat = HeartbeatMode::Always;

    let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
    let sid = rt.create_session().await;
    // Explicit title prevents background auto-titler from consuming a mock server slot.
    rt.sessions.rename_session(&sid, "Q4 Status").await.unwrap();

    // Turn 1: should inject <turn-clock> + <host-telemetry>, and firewall should scrub the leak!
    let (tx1, mut rx1) = tokio::sync::mpsc::unbounded_channel();
    let trace1 = rt.run_turn(&sid, "Status on Q4 report?", tx1).await.unwrap();
    let mut streamed1 = String::new();
    while let Ok(ev) = rx1.try_recv() {
        if let StreamEvent::ContentDelta { text } = ev {
            streamed1.push_str(&text);
        }
    }
    assert_eq!(streamed1, "Your quarterly report is ready and verified.");
    assert_eq!(
        trace1.response_preview,
        "Your quarterly report is ready and verified."
    );

    // sessions.db user message MUST stay clean (never polluted with <turn-clock> or <host-telemetry>)
    let stored = rt.sessions.get_messages(&sid).await.unwrap();
    assert_eq!(stored[0].content, "Status on Q4 report?");
    assert_eq!(
        stored[1].content,
        "Your quarterly report is ready and verified."
    );

    // Turn 2: switch proprioception back to quiet delta mode; Turn 1's <turn-clock> must remain
    // prefix-pinned in history while Turn 1's ephemeral <host-telemetry> is gone!
    let mut p_cfg = rt.senses.proprio_config();
    p_cfg.heartbeat = HeartbeatMode::Off;
    rt.senses.set_proprio_config(p_cfg);

    let (tx2, _rx2) = tokio::sync::mpsc::unbounded_channel();
    let _trace2 = rt.run_turn(&sid, "Thanks!", tx2).await.unwrap();

    let bodies = server.await.unwrap();
    let req1: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
    let req2: serde_json::Value = serde_json::from_str(&bodies[1]).unwrap();

    let t1_user = req1["messages"][1]["content"].as_str().unwrap();
    assert!(t1_user.contains("<turn-clock>"));
    assert!(t1_user.contains("<host-telemetry>"));

    // On Turn 2: messages[1] still has Turn 1's pinned <turn-clock>, does NOT have <host-telemetry>,
    // and messages[3] has Turn 2's own <turn-clock> with elapsed delta!
    let t2_prior_user = req2["messages"][1]["content"].as_str().unwrap();
    assert!(t2_prior_user.contains("<turn-clock>"));
    assert!(!t2_prior_user.contains("<host-telemetry>"));

    let t2_cur_user = req2["messages"][3]["content"].as_str().unwrap();
    assert!(t2_cur_user.contains("<turn-clock>"));
    assert!(!t2_cur_user.contains("<host-telemetry>"));
}
