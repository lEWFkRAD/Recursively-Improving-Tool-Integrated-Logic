#!/usr/bin/env python3
"""Unit tests for RSI v2 Phase 1 (coevolution_router hygiene) & Phase 2 (eval synth + fast loop)."""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import coevolution_router as cr  # noqa: E402
import rsi_eval_synth as synth  # noqa: E402
import rsi_fast_loop as fast  # noqa: E402


class TestRsiV2FastLoop(unittest.TestCase):
    def test_cloud_models_excluded_from_drafter_queue_and_noise_filtered(self) -> None:
        self.assertTrue(cr.is_non_tir_or_cloud_model("nous/google/gemini-4-neon"))
        self.assertTrue(cr.is_non_tir_or_cloud_model("openrouter/openai/gpt-5.4"))
        self.assertFalse(cr.is_non_tir_or_cloud_model("qwen4-35b-a3b"))
        self.assertFalse(cr.is_non_tir_or_cloud_model("inkling2-mini"))
        self.assertEqual(cr.low_decode_tps_threshold("qwen4-35b-a3b"), 80.0)
        self.assertEqual(cr.low_decode_tps_threshold("inkling2-mini"), 120.0)

        # User workspace exit-1 python traceback is NOT a harness bug
        self.assertFalse(
            cr.is_actionable_harness_audit_failure(
                "exec_command",
                "auto",
                "python3 gen_control_pcb.py",
                "command failed (exit status: 1): [stderr] Traceback (most recent call last): KeyError: 'foo'",
            )
        )
        # Empty web search is NOT a harness bug
        self.assertFalse(
            cr.is_actionable_harness_audit_failure(
                "web_search",
                "auto",
                "Web search: foo",
                "all web_search providers returned no results (SearXNG: 0 results)",
            )
        )
        # Timeout / plugin RPC error IS actionable
        self.assertTrue(
            cr.is_actionable_harness_audit_failure(
                "exec_command", "auto", "cargo test", "Error: tool call timed out after 120s"
            )
        )
        self.assertTrue(
            cr.is_actionable_harness_audit_failure(
                "plugin_tool",
                "auto",
                "browser.browser_screenshot args={}",
                'RPC error from \'browser\': {"code":-32000,"message":"URL must be a non-empty string."}',
            )
        )

    def test_eval_synth_and_deterministic_grader(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            frontier = root / "rsi_frontier_queue.jsonl"
            frontier.write_text(
                "\n".join(
                    [
                        json.dumps(
                            {
                                "id": "fr_1",
                                "trace_id": "t1",
                                "domain": "code",
                                "signal": "tir_bypass_burst",
                                "prompt_preview": "Inspect all Rust crates in modesty for SQLite pragmas and WAL mode",
                                "priority_score": 3,
                            }
                        ),
                        json.dumps(
                            {
                                "id": "fr_pii",
                                "trace_id": "t2",
                                "scope": "accounting",
                                "signal": "user_corrected",
                                "prompt_preview": "Check client_tax return for bearden-ledger.beancount",
                                "priority_score": 5,
                            }
                        ),
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            props = root / "proposals"
            props.mkdir()
            (props / "prop_abc.json").write_text(
                json.dumps(
                    {
                        "id": "prop_abc",
                        "title": "TIR bypass burst (high client tool fan-out with 0 TIR hops)",
                        "root_cause": "Agent ran 12 terminal calls with 0 TIR hops",
                        "suggested_layer": "modesty_harness",
                        "signal_count": 25,
                        "status": "pending",
                        "source_signals": ["tir_bypass_burst"],
                        "sample_trace": {
                            "summary": "terminal(ls && grep)",
                            "output_preview": "0 TIR hops",
                        },
                    }
                ),
                encoding="utf-8",
            )

            suite_path = root / "rsi_eval_suite.jsonl"
            cases, stats = synth.synthesize_eval_suite(
                frontier_path=frontier,
                proposals_dir=props,
                scopes_toml=root / "missing.toml",
                existing_suite_path=suite_path,
            )
            self.assertGreaterEqual(stats["total_cases"], 6)
            self.assertEqual(stats["skipped_pii"], 1)
            self.assertFalse(any("bearden-ledger" in c["prompt"] for c in cases))

            # Grader checks
            schema_case = next(c for c in cases if c["id"] == "anchor_schema_arguments_key")
            g_ok = synth.grade_eval_case(
                schema_case,
                '{"name": "convert_currency", "arguments": {"amount": 250, "from_currency": "USD", "to_currency": "EUR"}}',
            )
            self.assertTrue(g_ok["passed"])
            g_bleed = synth.grade_eval_case(
                schema_case,
                '{"name": "convert_currency", "args": {"amount": 250, "from_currency": "USD", "to_currency": "EUR"}}',
            )
            self.assertFalse(g_bleed["passed"])
            self.assertTrue(g_bleed["args_bleed"])

            # Efficiency-shaped reward: solved concise rollout beats solved verbose rollout,
            # and any solved rollout still strictly beats an unsolved failure.
            concise_case = next(c for c in cases if c["id"] == "anchor_harness_concise_no_overthink")
            g_short = synth.grade_eval_case(
                concise_case,
                "Barbatos listens on 127.0.0.1:8012 behind the :8010 door.",
                completion_tokens=16,
                reasoning_tokens=12,
            )
            g_long = synth.grade_eval_case(
                concise_case,
                "Barbatos listens on 127.0.0.1:8012 behind the :8010 door.",
                completion_tokens=16,
                reasoning_tokens=1800,
            )
            g_fail = synth.grade_eval_case(concise_case, "ok", completion_tokens=1, reasoning_tokens=0)
            self.assertTrue(g_short["passed"] and g_long["passed"])
            self.assertFalse(g_fail["passed"])
            self.assertGreater(g_short["shaped_score"], g_long["shaped_score"])
            self.assertGreater(g_long["shaped_score"], g_fail["shaped_score"])

            # Fast loop dry-run synthesizes a candidate skill bundle without touching live files
            skill_target = root / "skills" / "rsi-learned-routing.md"
            rep = fast.run_fast_loop(
                frontier_path=frontier,
                proposals_dir=props,
                suite_path=suite_path,
                scopes_toml=root / "missing.toml",
                skill_target=skill_target,
                report_path=root / "fast_report.json",
                live_eval=False,
                dry_run=False,
            )
            self.assertTrue(rep["has_candidate_patch"])
            self.assertFalse(skill_target.exists(), "Fast loop must never mutate live skill file directly")
            self.assertTrue(Path(rep["candidate_bundle_path"]).exists())


if __name__ == "__main__":
    unittest.main()
