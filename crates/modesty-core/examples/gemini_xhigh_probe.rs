//! Live probe for MOD-50 Correction 3: which Gemini model families accept
//! `reasoning_effort` tiers on Google's `/v1beta/openai` endpoint.
//!
//! Usage: `cargo run --offline -p modesty-core --example gemini_xhigh_probe`
//! Resolves the Gemini key from the encrypted vault (secret://routers/gemini),
//! never printing it. Prints one line per (model, effort) probe: PASS/FAIL +
//! the API error message when the tier is rejected.

use std::time::Duration;

use modesty_secrets::SecretVault;

const ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions";

/// (wire model, [efforts to probe]) covering every family row in MOD-50 section 4.
const PROBES: &[(&str, &[&str])] = &[
    (
        "gemini-4-neon",
        &["xhigh", "high", "medium", "low", "minimal", "none"],
    ),
    (
        "gemini-4-hydrogen",
        &["xhigh", "high", "medium", "low", "minimal", "none"],
    ),
    (
        "gemini-4-carbon",
        &["xhigh", "high", "medium", "low", "minimal"],
    ),
    ("gemini-3-pro", &["high", "medium", "low", "minimal"]),
    ("gemini-3.1-pro", &["high", "medium", "low", "minimal"]),
    (
        "gemini-3-flash",
        &["high", "medium", "low", "minimal", "none"],
    ),
    (
        "gemini-2.5-flash",
        &["high", "medium", "low", "minimal", "none"],
    ),
    (
        "gemini-2.5-pro",
        &["high", "medium", "low", "minimal", "none"],
    ),
];

#[tokio::main]
async fn main() {
    let data_dir = dirs::home_dir().expect("no home dir").join(".modesty");
    let vault = match SecretVault::open_or_create_auto(&data_dir, None) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("vault open failed: {e}");
            std::process::exit(1);
        }
    };
    let api_key = vault
        .get_unscoped("routers", "gemini")
        .or_else(|| vault.get_unscoped("llm", "gemini"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let Some(api_key) = api_key else {
        eprintln!("no secret://routers/gemini in vault; store it first");
        std::process::exit(1);
    };

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .build()
        .expect("http client");

    println!("=== MOD-50 live reasoning_effort probe (/v1beta/openai) ===");
    for (model, efforts) in PROBES {
        for effort in *efforts {
            let body = serde_json::json!({
                "model": model,
                "messages": [{"role": "user", "content": "Reply with exactly: OK"}],
                "max_tokens": 2048,
                "reasoning_effort": effort,
            });
            let mut hv = reqwest::header::HeaderValue::from_str(&format!("Bearer {api_key}"))
                .expect("header value");
            hv.set_sensitive(true);
            let res = http
                .post(ENDPOINT)
                .header(reqwest::header::AUTHORIZATION, hv)
                .json(&body)
                .send()
                .await;
            match res {
                Ok(r) => {
                    let status = r.status();
                    let text = r.text().await.unwrap_or_default();
                    if status.is_success() {
                        println!("PASS  {model:<18} effort={effort:<8}");
                    } else {
                        // Surface just the API error message, truncated.
                        let snippet: String = text.chars().take(220).collect();
                        println!(
                            "FAIL  {model:<18} effort={effort:<8} http={} {}",
                            status.as_u16(),
                            snippet.replace('\n', " ")
                        );
                    }
                }
                Err(e) => println!("ERR   {model:<18} effort={effort:<8} {e}"),
            }
        }
    }
}
