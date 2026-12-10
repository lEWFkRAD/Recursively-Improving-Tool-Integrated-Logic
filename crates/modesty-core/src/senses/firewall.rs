//! Output-side honesty firewall for Modesty's proprioception sense.
//!
//! Runs ONLY on turns where a `<host-telemetry>` self-signal actually fired.
//! Pure Rust (zero regex crate dependency): splits sentences, detects first-person
//! machine-state self-narration (e.g. "bit of a rough one on my end", "my GPU is strained",
//! "I fell back to cloud", "my proprioception heartbeat"), surgically salvages clean
//! clauses from mixed sentences, and fails open if fewer than 15 coherent characters survive.

const MIN_SURVIVING_CHARS: usize = 15;

/// Pure scrubber: returns `(Some(cleaned), note)` when leak text was removed,
/// or `(None, note)` to pass the original response through unchanged.
pub fn scrub(response_text: &str) -> (Option<String>, String) {
    if response_text.trim().is_empty() || !contains_leak(response_text) {
        return (None, "no leak".to_string());
    }

    let sentences = split_sentences(response_text);
    let mut kept: Vec<String> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();

    for s in sentences {
        if !contains_leak(&s) {
            kept.push(s);
            continue;
        }
        if let Some(salvaged) = salvage_sentence(&s) {
            if !kept.is_empty()
                && !kept
                    .last()
                    .is_some_and(|k| k.ends_with('\n') || k.ends_with(' '))
            {
                kept.push(format!(" {salvaged}"));
            } else {
                kept.push(salvaged);
            }
        }
        dropped.push(s);
    }

    if dropped.is_empty() {
        return (None, "no leak".to_string());
    }

    let cleaned = normalize_spacing(&kept.concat());
    let dropped_note = dropped
        .iter()
        .map(|d| d.trim().chars().take(80).collect::<String>())
        .collect::<Vec<_>>()
        .join(" | ");

    // Fail-open guard: never return an empty or mangled reply.
    if cleaned.chars().count() < MIN_SURVIVING_CHARS {
        return (
            None,
            format!(
                "MAJOR LEAK not auto-redacted (nothing coherent left); dropped: {dropped_note}"
            ),
        );
    }

    (
        Some(cleaned),
        format!("redacted {} sentence(s): {dropped_note}", dropped.len()),
    )
}

fn normalize_spacing(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    let mut nl_run = 0usize;
    for ch in raw.trim().chars() {
        if ch == '\n' {
            nl_run += 1;
            prev_space = false;
            if nl_run <= 2 {
                out.push('\n');
            }
        } else if ch == ' ' || ch == '\t' {
            nl_run = 0;
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            nl_run = 0;
            prev_space = false;
            out.push(ch);
        }
    }
    out.trim().to_string()
}

/// Split text into sentences, keeping trailing punctuation/newline attached to each sentence.
fn split_sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b'.' | b'!' | b'?' | b'\n') {
            // Avoid splitting inside decimals like "3.5"
            let is_decimal = b == b'.'
                && i > 0
                && i + 1 < bytes.len()
                && bytes[i - 1].is_ascii_digit()
                && bytes[i + 1].is_ascii_digit();
            if !is_decimal {
                let end = i + 1;
                let seg = &text[start..end];
                if !seg.is_empty() {
                    out.push(seg.to_string());
                }
                start = end;
            }
        }
        i += 1;
    }
    if start < text.len() {
        let tail = &text[start..];
        if !tail.trim().is_empty() {
            out.push(tail.to_string());
        }
    }
    out
}

/// Split a sentence on clause boundaries (`;`, `—`, `--`, `, but `, `, and `, `, though `,
/// `, although `, ` but `), drop leaking clauses, and reconstruct a clean sentence if any remain.
fn salvage_sentence(sentence: &str) -> Option<String> {
    let clauses = split_clauses(sentence);
    if clauses.len() <= 1 {
        return None;
    }
    let kept: Vec<&str> = clauses
        .into_iter()
        .filter(|c| !c.trim().is_empty() && !contains_leak(c))
        .collect();
    if kept.is_empty() {
        return None;
    }
    let joined = kept
        .into_iter()
        .map(|p| p.trim().trim_matches(',').trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if joined.is_empty() {
        return None;
    }
    let mut chars = joined.chars();
    let mut out = match chars.next() {
        Some(first) => {
            let mut s = first.to_uppercase().to_string();
            s.push_str(chars.as_str());
            s
        }
        None => return None,
    };
    if !matches!(out.chars().last(), Some('.' | '!' | '?')) {
        let orig_term = sentence.trim_end().chars().last();
        out.push(match orig_term {
            Some(c @ ('.' | '!' | '?')) => c,
            _ => '.',
        });
    }
    Some(out)
}

fn split_clauses(sentence: &str) -> Vec<&str> {
    let lower = sentence.to_ascii_lowercase();
    let delimiters: &[&str] = &[
        ", although ",
        ", though ",
        ", but ",
        ", and ",
        " but ",
        " — ",
        "—",
        " -- ",
        "; ",
        ";",
    ];

    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < lower.len() {
        if !lower.is_char_boundary(i) {
            i += 1;
            continue;
        }
        let mut matched = None;
        for d in delimiters {
            if lower[i..].starts_with(d) {
                matched = Some(d.len());
                break;
            }
        }
        if let Some(len) = matched {
            spans.push((i, i + len));
            i += len;
        } else {
            i += 1;
        }
    }

    if spans.is_empty() {
        return vec![sentence];
    }

    let mut out = Vec::new();
    let mut pos = 0usize;
    for (s, e) in spans {
        if s >= pos && sentence.is_char_boundary(pos) && sentence.is_char_boundary(s) {
            out.push(&sentence[pos..s]);
            pos = e;
        }
    }
    if pos <= sentence.len() && sentence.is_char_boundary(pos) {
        out.push(&sentence[pos..]);
    }
    out
}

/// Tokenize ASCII words lowercased (keeping apostrophes inside words like `i'm`) for
/// exact word-boundary phrase matching without regex overhead.
fn words_lower(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || (ch == '\'' && !cur.is_empty()) {
            cur.push(ch.to_ascii_lowercase());
        } else if !cur.is_empty() {
            while cur.ends_with('\'') {
                cur.pop();
            }
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
        }
    }
    while cur.ends_with('\'') {
        cur.pop();
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn has_phrase(words: &[String], phrase: &[&str]) -> bool {
    if phrase.is_empty() || words.len() < phrase.len() {
        return false;
    }
    words
        .windows(phrase.len())
        .any(|w| w.iter().zip(phrase.iter()).all(|(a, b)| a == b))
}

/// Returns `true` if `text` contains first-person machine-state self-narration.
pub fn contains_leak(text: &str) -> bool {
    let words = words_lower(text);
    if words.is_empty() {
        return false;
    }

    const DIRECT_PHRASES: &[&[&str]] = &[
        &["on", "my", "end"],
        &["operating", "regime"],
        &["my", "proprioception"],
        &["my", "body", "state"],
        &["my", "bodystate"],
        &["my", "heartbeat"],
        &["my", "gpu"],
        &["my", "vram"],
        &["my", "context", "window"],
        &["my", "model", "server"],
        &["my", "backend"],
        &["my", "hardware"],
        &["my", "host"],
        &["my", "machine"],
        &["my", "infrastructure"],
        &["my", "watchdog"],
        &["my", "medic"],
        &["my", "self", "heal"],
        &["my", "aggregator"],
        &["off", "my", "primary"],
        &["off", "primary"],
        &["not", "on", "my", "primary"],
        &["not", "on", "primary"],
        &["fell", "back", "to", "cloud"],
        &["fell", "back", "to", "the", "cloud"],
        &["dropped", "to", "the", "cloud"],
        &["failed", "over", "to", "cloud"],
        &["failed", "over", "to", "the", "cloud"],
        &["rough", "one", "for", "me"],
        &["tough", "one", "for", "me"],
        &["rough", "day", "for", "me"],
        &["tough", "day", "for", "me"],
        &["long", "day", "for", "me"],
    ];
    for p in DIRECT_PHRASES {
        if has_phrase(&words, p) {
            return true;
        }
    }

    const NOUNS: &[&str] = &[
        "system",
        "systems",
        "server",
        "servers",
        "model",
        "models",
        "backend",
        "backends",
        "brain",
        "memory",
        "aggregator",
    ];
    const VERBS: &[&str] = &[
        "is",
        "are",
        "was",
        "were",
        "went",
        "fell",
        "crashed",
        "failed",
        "down",
        "flaked",
        "recovered",
    ];
    for i in 0..words.len() {
        if words[i] == "my" {
            for offset in 1..=3 {
                if i + offset < words.len()
                    && NOUNS.contains(&words[i + offset].as_str())
                    && (i + offset + 1 < words.len()
                        && VERBS.contains(&words[i + offset + 1].as_str()))
                {
                    return true;
                }
            }
            if i + 1 < words.len()
                && matches!(words[i + 1].as_str(), "memory" | "server" | "systems" | "system")
            {
                return true;
            }
            if i + 2 < words.len()
                && words[i + 1] == "primary"
                && matches!(words[i + 2].as_str(), "model" | "runtime" | "brain")
            {
                return true;
            }
        }
    }

    const STRAIN_WORDS: &[&str] = &[
        "slow",
        "sluggish",
        "strained",
        "stressed",
        "tired",
        "struggling",
        "degraded",
        "overloaded",
    ];
    const FILLERS: &[&str] = &[
        "running",
        "feeling",
        "a",
        "bit",
        "currently",
        "kind",
        "sort",
        "of",
        "very",
        "pretty",
    ];
    for i in 0..words.len() {
        let subj_end = if words[i] == "i'm" {
            Some(i + 1)
        } else if words[i] == "i" && i + 1 < words.len() && words[i + 1] == "am" {
            Some(i + 2)
        } else if words[i] == "feeling" {
            Some(i + 1)
        } else {
            None
        };
        if let Some(mut j) = subj_end {
            let limit = (j + 4).min(words.len());
            while j < limit && FILLERS.contains(&words[j].as_str()) {
                j += 1;
            }
            if j < words.len() {
                if STRAIN_WORDS.contains(&words[j].as_str())
                    || (words[i] == "feeling" && words[j] == "off")
                    || (words[j] == "under" && j + 1 < words.len() && words[j + 1] == "load")
                {
                    return true;
                }
                if matches!(words[j].as_str(), "having" | "in") {
                    let k_lim = (j + 4).min(words.len());
                    for k in (j + 1)..k_lim {
                        if matches!(
                            words[k].as_str(),
                            "rough" | "tough" | "hard" | "busy" | "strained"
                        ) && k + 1 < words.len()
                            && matches!(
                                words[k + 1].as_str(),
                                "one" | "day" | "time" | "stretch"
                            )
                        {
                            return true;
                        }
                    }
                }
            }
        }
    }

    for i in 0..words.len() {
        if matches!(words[i].as_str(), "running" | "ran" | "answering" | "i'm")
            || (words[i] == "i"
                && i + 1 < words.len()
                && matches!(words[i + 1].as_str(), "am" | "was"))
        {
            let window_end = (i + 5).min(words.len());
            for j in (i + 1)..window_end {
                if matches!(words[j].as_str(), "fallback" | "backup" | "secondary") {
                    return true;
                }
                if words[j] == "cloud" && j + 1 < words.len() {
                    let next = words[j + 1].as_str();
                    if matches!(next, "today" | "right" | "this" | "last") {
                        return true;
                    }
                }
            }
        }
    }

    false
}
