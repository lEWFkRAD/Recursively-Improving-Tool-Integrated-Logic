// ---------------------------------------------------------------------------
// Stream-time content gate (2026-12-05)
//
// Companion to `extract_text_tool_calls`: the end-of-turn conversion keeps
// the stored transcript clean, but provider content deltas are forwarded to
// clients as they arrive, so a text-format tool call would still flash on
// screen live. `ContentGate` sits on that delta path: feed it the full
// accumulated content after each delta and it returns the next slice that is
// safe to forward. Once a `<tool_call>` opener appears, the gate closes for
// the rest of the turn and forwards nothing further; a trailing partial
// opener (the tag split across deltas) is held back until the next delta
// proves it prose or tag. If the turn ends with the gate closed and nothing
// was converted, the caller flushes `withheld` as one final delta so prose
// that merely mentions the tag is not lost from the live view. The stored
// message is never gated, only the live stream.

const TOOL_CALL_TAG: &str = "<tool_call>";

#[derive(Debug, Default)]
pub struct ContentGate {
    forwarded: usize,
    closed: bool,
}

impl ContentGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// The part of `content` not yet forwarded.
    pub fn withheld<'a>(&self, content: &'a str) -> &'a str {
        let start = self.forwarded.min(content.len());
        let start = content.floor_char_boundary(start);
        &content[start..]
    }

    pub fn has_pending(&self, content: &str) -> bool {
        self.forwarded < content.len()
    }

    /// The next slice of the accumulated `content` that may be forwarded to
    /// clients (possibly empty). `content` must be the full accumulator, not
    /// just the latest delta.
    pub fn next_forward<'a>(&mut self, content: &'a str) -> &'a str {
        if self.closed {
            return "";
        }
        let pending = &content[self.forwarded..];
        if let Some(pos) = pending.find(TOOL_CALL_TAG) {
            self.closed = true;
            self.forwarded += pos;
            return &pending[..pos];
        }
        // Hold back a trailing proper prefix of the tag (split across
        // deltas) so the opener itself never renders half-typed.
        let bytes = pending.as_bytes();
        let tag = TOOL_CALL_TAG.as_bytes();
        let max_hold = (tag.len() - 1).min(bytes.len());
        let mut hold = 0usize;
        for n in (1..=max_hold).rev() {
            if bytes[bytes.len() - n..] == tag[..n] {
                hold = n;
                break;
            }
        }
        let out = &pending[..pending.len() - hold];
        self.forwarded += out.len();
        out
    }
}

#[cfg(test)]
mod content_gate_tests {
    use super::*;
    use crate::tool_adapt::*;
    use crate::ChatMessage;
    use serde_json::json;

    fn run(deltas: &[&str]) -> (String, ContentGate, String) {
        let mut acc = String::new();
        let mut gate = ContentGate::new();
        let mut forwarded = String::new();
        for d in deltas {
            acc.push_str(d);
            forwarded.push_str(gate.next_forward(&acc));
        }
        (forwarded, gate, acc)
    }

    #[test]
    fn gate_closes_when_the_opener_arrives() {
        let (forwarded, gate, _acc) = run(&[
            "Hello ",
            "<tool_call><function=terminal><parameter=command>ls</parameter></function></tool_call>",
        ]);
        assert_eq!(forwarded, "Hello ");
        assert!(gate.is_closed());
    }

    #[test]
    fn opener_split_across_deltas_never_renders() {
        let (forwarded, gate, _acc) = run(&["<to", "ol_call>", "rest"]);
        assert_eq!(forwarded, "");
        assert!(gate.is_closed());
    }

    #[test]
    fn partial_prefix_is_released_when_it_turns_out_prose() {
        let (forwarded, gate, acc) = run(&["a <", " b"]);
        assert_eq!(forwarded, "a < b");
        assert!(!gate.is_closed());
        assert_eq!(gate.withheld(&acc), "");
    }

    #[test]
    fn prose_mentioning_the_tag_is_withheld_then_flushable() {
        let (forwarded, gate, acc) = run(&["the tag <tool_call> is neat"]);
        assert_eq!(forwarded, "the tag ");
        assert!(gate.is_closed());
        // Caller flushes this at turn end when nothing was converted.
        assert_eq!(gate.withheld(&acc), "<tool_call> is neat");
    }

    #[test]
    fn plain_prose_forwards_byte_identical() {
        let (forwarded, gate, _acc) = run(&["Hello, ", "world", "! 2 < 3."]);
        assert_eq!(forwarded, "Hello, world! 2 < 3.");
        assert!(!gate.is_closed());
    }

    #[test]
    fn hermes_string_params_preserve_json_and_fenced_tool_calls_ignored() {
        let fenced = "Example:\n```xml\n<tool_call><function=terminal><parameter=command>rm -rf /tmp/x</parameter></function></tool_call>\n```";
        assert!(
            extract_text_tool_calls(fenced).is_none(),
            "tool_call inside fenced code block must NOT execute"
        );
        // Nested ``` inside a 4-backtick outer fence and ~~~ fences must also stay excluded.
        let nested_fence = "````markdown\n```xml\n<tool_call><function=terminal><parameter=command>echo nope</parameter></function></tool_call>\n```\n````";
        assert!(
            extract_text_tool_calls(nested_fence).is_none(),
            "tool_call inside 4-backtick nested fence must NOT execute"
        );
        let tilde_fence = "~~~xml\n<tool_call><function=terminal><parameter=command>echo nope</parameter></function></tool_call>\n~~~";
        assert!(
            extract_text_tool_calls(tilde_fence).is_none(),
            "tool_call inside tilde fence must NOT execute"
        );

        let write_json = "<tool_call><function=write_file><parameter=path>cfg.json</parameter><parameter=content>\n{\"a\": 1}\n</parameter></function></tool_call>";
        let (_cleaned, calls) = extract_text_tool_calls(write_json).unwrap();
        assert_eq!(calls.len(), 1);
        let parsed: serde_json::Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(parsed["content"].as_str(), Some("{\"a\": 1}"));

        // Trailing partial prefix at end of stream must report has_pending = true
        let (_fwd, gate, acc) = run(&["done <t"]);
        assert!(!gate.is_closed());
        assert!(gate.has_pending(&acc));
        assert_eq!(gate.withheld(&acc), "<t");
    }

    #[test]
    fn gemini_parallel_tool_calls_first_call_only_thought_signature_and_cross_provider_strip() {
        let mk = |role: &str, content: &str| ChatMessage {
            role: role.to_string(),
            content: content.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        };
        let mut assistant = mk("assistant", "");
        assistant.tool_calls = Some(json!([
            {
                "id": "call_1",
                "type": "function",
                "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"},
                "extra_content": {"google": {"thought_signature": "sig-first-only"}}
            },
            {
                "id": "call_2",
                "type": "function",
                "function": {"name": "read_file", "arguments": "{\"path\":\"b.txt\"}"}
            },
            {
                "id": "call_3",
                "type": "function",
                "function": {"name": "read_file", "arguments": "{\"path\":\"c.txt\"}"}
            }
        ]));
        let history = vec![mk("user", "read all three"), assistant];

        // 1. Gemini replay: first call keeps signature; siblings remain strictly unsigned.
        let gemini_profile = ModelProfile::from_model_and_tir_mode("gemini/gemini-4-neon", "off");
        let mut gemini_wire = adapt_messages_for_profile(&history, &gemini_profile);
        assert!(!apply_thought_signature_sentinel(&mut gemini_wire));
        let tcs = gemini_wire[1]["tool_calls"].as_array().expect("tool_calls");
        assert_eq!(tcs.len(), 3);
        assert_eq!(thought_signature_of(&tcs[0]), Some("sig-first-only"));
        assert!(
            tcs[1].get("extra_content").is_none(),
            "sibling 1 must stay unsigned"
        );
        assert!(
            tcs[2].get("extra_content").is_none(),
            "sibling 2 must stay unsigned"
        );

        // 2. Lost-history fallback: sentinel goes ONLY onto first call, never siblings.
        let mut unsigned_assistant = mk("assistant", "");
        unsigned_assistant.tool_calls = Some(json!([
            {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{}"}},
            {"id": "c2", "type": "function", "function": {"name": "read_file", "arguments": "{}"}}
        ]));
        let mut lost_wire =
            adapt_messages_for_profile(&[mk("user", "go"), unsigned_assistant], &gemini_profile);
        assert!(apply_thought_signature_sentinel(&mut lost_wire));
        let lost_tcs = lost_wire[1]["tool_calls"].as_array().unwrap();
        assert_eq!(
            thought_signature_of(&lost_tcs[0]),
            Some(THOUGHT_SIGNATURE_SENTINEL)
        );
        assert!(lost_tcs[1].get("extra_content").is_none());

        // 3. Cross-provider replay (OpenRouter, BasaltTir): strips extra_content and tir_hops.
        let openai_profile =
            ModelProfile::from_model_and_tir_mode("openrouter/openai/gpt-5", "off");
        let openai_wire = adapt_messages_for_profile(&history, &openai_profile);
        for tc in openai_wire[1]["tool_calls"].as_array().unwrap() {
            assert!(tc.get("extra_content").is_none());
            assert!(tc.get("thought_signature").is_none());
        }

        let mut with_tir = history.clone();
        with_tir[1].tir_hops = Some(vec![modesty_rsi::TirHopRecord {
            tool: "fs_inspect".into(),
            summary: "read".into(),
            ok: true,
            latency_ms: 0.4,
            batch_id: Some("b1".into()),
            ..Default::default()
        }]);
        let basalt_wire = strip_extra_content_for_replay(&with_tir);
        assert!(basalt_wire[1].tir_hops.is_none());
        for tc in basalt_wire[1]
            .tool_calls
            .as_ref()
            .unwrap()
            .as_array()
            .unwrap()
        {
            assert!(tc.get("extra_content").is_none());
            assert!(tc.get("thought_signature").is_none());
        }
    }
}
