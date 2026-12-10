use std::borrow::Cow;
use std::sync::OnceLock;

use serde_json::{json, Value};

use modesty_effects::EffectRequest;

use crate::llm::ToolCall;
use crate::scopes::ScopeDefinition;

use super::{tool_call_to_effect_with_cwd, ModestyRuntime};

impl ModestyRuntime {
    pub fn builtin_tool_specs_ref() -> &'static [Value] {
        static SPECS: OnceLock<Vec<Value>> = OnceLock::new();
        SPECS.get_or_init(|| {
            vec![
                json!({
                    "type": "function",
                    "function": {
                        "name": "apply_verified_diff",
                        "description": "Apply a unified diff (ideally from Basalt TIR sandbox_diff with VERIFIED PASS) to the real workspace.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "repo_dir": {"type": "string", "description": "Workspace repo directory"},
                                "diff": {"type": "string", "description": "Unified diff text"},
                                "verified_badge": {"type": "boolean", "description": "True only if verified by TIR sandbox_test"}
                            },
                            "required": ["repo_dir", "diff"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "write_file",
                        "description": "Create or overwrite an entire file in the real workspace. For modifying existing files, prefer `edit_file`.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string"},
                                "content": {"type": "string"}
                            },
                            "required": ["path", "content"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "edit_file",
                        "description": "Surgical search-and-replace inside an existing file (replaces first exact occurrence of old_str with new_str). Much faster and more token-efficient than write_file.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string"},
                                "old_str": {"type": "string", "description": "Exact existing snippet to replace"},
                                "new_str": {"type": "string", "description": "Replacement text"}
                            },
                            "required": ["path", "old_str", "new_str"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "read_file",
                        "description": "Read a file or line range (transparently accelerated in-GPU by Basalt TIR when inside the workspace).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string"},
                                "offset": {"type": "integer", "description": "1-based start line"},
                                "limit": {"type": "integer", "description": "Max lines to read"}
                            },
                            "required": ["path"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "search_files",
                        "description": "Search workspace files by regex pattern or filename glob (transparently accelerated in-GPU by Basalt TIR).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "pattern": {"type": "string"},
                                "path": {"type": "string"},
                                "glob": {"type": "string"},
                                "target": {"type": "string", "enum": ["content", "files"]},
                                "ignore_case": {"type": "boolean"}
                            }
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "terminal",
                        "description": "Run a shell command in the workspace. Read-only commands (ls, find, cat, head, tail, rg, grep, git status/diff/log) are transparently intercepted in-GPU by Basalt TIR; mutating commands and tests run in the workspace.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "command": {"type": "string"},
                                "workdir": {"type": "string"},
                                "cwd": {"type": "string"},
                                "timeout_secs": {"type": "integer", "description": "Optional per-command timeout in seconds (1..=1800, default 120). Set lower for quick probes or higher for long builds/tests."}
                            },
                            "required": ["command"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "self_rebuild",
                        "description": "Verify, test (node --check + cargo test --offline), compile release binary, commit git checkpoint, and optionally hot-reload Modesty's own harness (~/modesty or $MODESTY_REPO_DIR) with automatic rollback if health check fails.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "commit_message": {"type": "string", "description": "Short git commit message describing the self-modification"},
                                "restart": {"type": "boolean", "description": "Restart modesty.service after verified build (with auto-rollback on health failure)"},
                                "ui_only": {"type": "boolean", "description": "Set true when only desktop/renderer/* files changed to skip Rust recompile"}
                            },
                            "required": ["commit_message"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "file_attach",
                        "description": "Attach a local file to the current turn so it can be shown/downloaded in the chat. Validates the file exists and reports its name and size. Use this to deliver a report, page, or artifact as a file attachment instead of pasting raw content.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string", "description": "Absolute or workspace-relative path to the file to attach"},
                                "label": {"type": "string", "description": "Optional short label shown alongside the attachment"}
                            },
                            "required": ["path"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "web_search",
                        "description": "Search the public web for current or external information. Returns result titles, URLs, and snippets. Use web_fetch afterwards to read a promising result in full.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "query": {"type": "string", "description": "Search query"},
                                "count": {"type": "integer", "description": "Max results to return (1-10, default 5)"},
                                "domain": {"type": "string", "description": "Optional domain restriction (e.g. docs.rs, github.com)"},
                                "recency": {"type": "string", "enum": ["day", "week", "month", "year"], "description": "Optional recency filter"}
                            },
                            "required": ["query"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "web_fetch",
                        "description": "Fetch an http(s) URL and return its readable text (HTML pages are stripped to text and capped). Use to read articles, docs, and pages found via web_search.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "url": {"type": "string", "description": "The http(s) URL to fetch"}
                            },
                            "required": ["url"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "plan_set",
                        "description": "Save the steps of this session's plan (created with /plan). Steps are short imperative strings in execution order. Replaces any existing steps. In plan drafting, call this first and present the steps; do not execute them until the user approves with /plan go.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "steps": {"type": "array", "items": {"type": "string"}, "description": "The plan steps in order"}
                            },
                            "required": ["steps"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "plan_step",
                        "description": "Update one step of this session's plan while executing it. step is 1-based. Call with status active when you start a step and done when you finish it; skipped when it cannot be done.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "step": {"type": "integer", "description": "1-based step number"},
                                "status": {"type": "string", "enum": ["pending", "active", "done", "skipped"]}
                            },
                            "required": ["step", "status"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "goal_update",
                        "description": "Append a brief progress note to the user's active goal (set with /goal). Use when work meaningfully advances the goal. Only the user closes a goal.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "note": {"type": "string", "description": "One-line progress note"}
                            },
                            "required": ["note"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "session_stats",
                        "description": "Inspect verified kernel-recorded telemetry from rsi.db for this session (default) or recent sessions: exact native TIR hop counts/tools/latencies, outer harness tool call counts, KV cache hit rates, context occupancy (context_tokens / peak_prompt_tokens — note prompt_tokens is cumulative summed across all outer tool rounds in a turn), KV rollbacks/folds, and decode tok/s. Always call this when asked about TIR hops, tool usage counts, context usage, or KV/speed telemetry instead of guessing from memory.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "scope": {
                                    "type": "string",
                                    "enum": ["current", "recent"],
                                    "description": "current (default): turns in the current session; recent: recent turns across all sessions"
                                },
                                "session_id": {
                                    "type": "string",
                                    "description": "Optional session UUID or >=6-char prefix to inspect instead of the current session"
                                },
                                "limit": {
                                    "type": "integer",
                                    "description": "Max turns to return (1-30, default 10)"
                                },
                                "include_hops": {
                                    "type": "boolean",
                                    "description": "Include individual TIR hop tool/summary/latency entries (default true for current session, false for recent)"
                                }
                            }
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "body_state",
                        "description": "Read the live status of the host machine and runtime this assistant runs on: local inference engine (Barbatos/Basalt), GPU temperature/VRAM/utilization, host RAM/load, disk space, Tailscale mesh peers, context occupancy, pending approvals, open sentinel cases, active background tasks/subagents, Hindsight memory reachability, and optional Command Center rollup. Use when the user asks about system/machine health, hardware pressure, or when a task failure suggests a local model server or service may be down.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "detail": {
                                    "type": "string",
                                    "enum": ["summary", "full"],
                                    "description": "summary (default): concise engine, harness, and primary hardware status + anything needing attention; full: every tracked hardware sensor and system."
                                }
                            }
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "search_session",
                        "description": "Search the current session's full verbatim history in sessions.db (FTS5 + substring fallback) and return matching 1-based turn numbers with snippets. Use when recalling an earlier decision, detail, or compacted turn from this session.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "query": {
                                    "type": "string",
                                    "description": "Keywords, phrase, file path, or symbol to search for in this session"
                                },
                                "limit": {
                                    "type": "integer",
                                    "description": "Max hits to return (1-25, default 8)"
                                },
                                "include_tool_outputs": {
                                    "type": "boolean",
                                    "description": "Also search raw tool outputs in addition to user/assistant turns (default false)"
                                }
                            },
                            "required": ["query"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "read_session",
                        "description": "Read earlier turns from the current session's full verbatim history in sessions.db. Omit start_turn to get a compact Turn Map (TOC) of every turn in the session, or pass start_turn (and optional end_turn) to read those 1-based turns verbatim.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "start_turn": {
                                    "type": "integer",
                                    "description": "1-based starting user turn number to read verbatim; omit to return a compact Turn Map (TOC) of all turns"
                                },
                                "end_turn": {
                                    "type": "integer",
                                    "description": "1-based inclusive ending user turn number (defaults to start_turn)"
                                },
                                "include_tool_outputs": {
                                    "type": "boolean",
                                    "description": "Include raw tool outputs in the returned turns (default false)"
                                },
                                "max_chars": {
                                    "type": "integer",
                                    "description": "Character budget for the response (1000-32000, default 12000)"
                                }
                            }
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "memory_update",
                        "description": "Update Modesty's durable local memory files (~/.modesty/MEMORY.md, USER.md, or SOUL.md). Use append for adding a new fact or replace to rewrite cleanly. Never write raw secrets or API keys.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "file": {"type": "string", "enum": ["MEMORY.md", "USER.md", "SOUL.md"]},
                                "mode": {"type": "string", "enum": ["append", "replace"]},
                                "content": {"type": "string", "description": "Text to append or full replacement content"}
                            },
                            "required": ["file", "mode", "content"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "hindsight_recall",
                        "description": "Search long-term memories in Hindsight (shared across Hermes and Modesty).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "query": {"type": "string"},
                                "budget": {"type": "string", "enum": ["low", "mid", "high"]}
                            },
                            "required": ["query"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "hindsight_retain",
                        "description": "Store an important fact, decision, or preference into Hindsight long-term memory.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "content": {"type": "string"},
                                "context": {"type": "string"}
                            },
                            "required": ["content"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "hindsight_reflect",
                        "description": "Synthesize a reasoned answer from Hindsight long-term memories.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "query": {"type": "string"},
                                "budget": {"type": "string", "enum": ["low", "mid", "high"]}
                            },
                            "required": ["query"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "subagent",
                        "description": "Delegate focused subtasks to concurrent specialist subagents across Basalt GPU slots, and inspect or steer them live. Actions: spawn, wait, list, inspect, steer, pause, resume, stop, kill.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string", "enum": ["spawn", "wait", "list", "inspect", "steer", "pause", "resume", "stop", "kill"]},
                                "role": {"type": "string", "description": "Short specialist role label (e.g. research, reviewer, coder, debugger)"},
                                "persona": {"type": "string", "description": "Persona name (coder, researcher, security-reviewer, accountant)"},
                                "prompt": {"type": "string", "description": "Self-contained subtask prompt (for action=spawn)"},
                                "context": {"type": "string", "description": "Optional extra context, file paths, or constraints passed to the subagent (for action=spawn)"},
                                "read_only": {"type": "boolean", "description": "Restrict to read-only tools (default true for research/reviewer/audit)"},
                                "wait": {"type": "boolean", "description": "Wait for completion before returning (default true for spawn; optional for steer)"},
                                "max_steps": {"type": "integer", "description": "Max tool rounds (1-20, default 8 for spawn, 6 for steer resume)"},
                                "model": {"type": "string", "description": "Optional model override for this subagent (defaults to current session model)"},
                                "thinking_level": {"type": "string", "enum": ["off", "low", "medium", "high", "max"], "description": "Optional thinking effort override for this subagent"},
                                "tools": {"type": "array", "items": {"type": "string"}, "description": "Optional tool name allowlist narrowing this subagent's tools"},
                                "cwd": {"type": "string", "description": "Optional working directory override inside active scope (for action=spawn)"},
                                "ids": {"type": "array", "items": {"type": "string"}, "description": "Subagent IDs (for action=wait)"},
                                "timeout_secs": {"type": "integer", "description": "Wait/execution timeout in seconds (default 180)"},
                                "id": {"type": "string", "description": "Subagent ID (for inspect, steer, pause, resume, stop, kill)"},
                                "message": {"type": "string", "description": "Steering guidance or follow-up instruction (for action=steer; resumes completed subagents with preserved context)"},
                                "interrupt": {"type": "boolean", "description": "If true on action=steer, interrupt the subagent's in-flight LLM step immediately to redirect it"},
                                "tail_events": {"type": "integer", "description": "Number of recent trace events to return (for action=inspect, default 20)"},
                                "all": {"type": "boolean", "description": "If true on action=kill, kill all active subagents in the current session"}
                            },
                            "required": ["action"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "bg_task",
                        "description": "Run and manage persistent background shell processes (dev servers, watchers, long builds). Actions: run, list, output, send, kill.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string", "enum": ["run", "list", "output", "send", "kill"]},
                                "command": {"type": "string", "description": "Shell command (for action=run)"},
                                "cwd": {"type": "string", "description": "Optional working directory (for action=run)"},
                                "label": {"type": "string", "description": "Optional short label (for action=run)"},
                                "id": {"type": "string", "description": "Task ID (for output, send, kill)"},
                                "tail_lines": {"type": "integer", "description": "Number of tail lines (for output, default 80)"},
                                "input": {"type": "string", "description": "Text written to stdin (for action=send)"}
                            },
                            "required": ["action"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "job",
                        "description": "Create and manage durable, crash-resumable multi-hour jobs backed by jobs.db (with Kiln overlay pinning, background priority, git worktree checkpoints, and verbatim narrative stream). Actions: create, start, resume, list, status, reports, narrative, narrate, amend, control. Note: human approvals and independent verification cannot be self-granted via this tool.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string", "enum": ["create", "start", "resume", "list", "status", "reports", "narrative", "narrate", "amend", "control"]},
                                "job_id": {"type": "string", "description": "Job UUID (for start, resume, status, reports, narrative, narrate, amend, control)"},
                                "goal": {"type": "string", "description": "High-level job goal (for action=create)"},
                                "steps": {"type": "array", "items": {"type": "object"}, "description": "Array of JobPlan StepSpec objects (for action=create or action=amend)"},
                                "workdir": {"type": "string", "description": "Optional working directory relative to job-work or absolute within scope (for action=create)"},
                                "git_repo": {"type": "string", "description": "Optional git repo root for isolated per-job worktree checkpoints (for action=create)"},
                                "git_base_ref": {"type": "string", "description": "Optional git base ref/SHA (default HEAD, for action=create)"},
                                "est_minutes": {"type": "integer", "description": "Estimated duration in minutes (for action=create)"},
                                "max_steps": {"type": "integer", "description": "Optional step budget cap (for action=create)"},
                                "max_wall_secs": {"type": "integer", "description": "Optional active wall-clock budget cap in seconds (for action=create)"},
                                "max_loop_passes": {"type": "integer", "description": "Optional loop-pass budget cap (for action=create)"},
                                "accept_new_version": {"type": "boolean", "description": "Explicitly accept a version/overlay change on resume"},
                                "insert_after": {"type": "string", "description": "Anchor step id for append-only plan amendment (for action=amend)"},
                                "kind": {"type": "string", "description": "Narrative entry kind: decision | rejected_alternative | constraint | open_question | note (for action=narrate)"},
                                "text": {"type": "string", "description": "Verbatim narrative text (for action=narrate)"},
                                "supersedes": {"type": "integer", "description": "Optional prior narrative entry id superseded by this entry (for action=narrate)"},
                                "control": {"type": "string", "enum": ["run", "pause", "stop", "kill"], "description": "Control plane value (for action=control)"}
                            },
                            "required": ["action"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "load_skill",
                        "description": "Load the full SKILL.md instructions and helper script list for a skill from the Available Skills catalog.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string", "description": "Skill name from the catalog"}
                            },
                            "required": ["name"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "ask_user",
                        "description": "Ask the user a structured clarifying question and pause until they answer. Use only when genuine ambiguity blocks progress.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "question": {"type": "string", "description": "Clear concise question for the user"},
                                "options": {"type": "array", "items": {"type": "string"}, "description": "Suggested choices"},
                                "multi_select": {"type": "boolean", "description": "Allow selecting multiple choices (default false)"}
                            },
                            "required": ["question"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "mcp_plugin",
                        "description": "Inspect or call deferred MCP plugins listed under Available MCP Plugins. Use action='describe' to inspect tool schemas for a plugin, or action='call' to invoke a plugin tool.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string", "enum": ["list", "describe", "call"]},
                                "plugin": {"type": "string", "description": "Plugin name (for describe/call)"},
                                "tool": {"type": "string", "description": "Tool name within the plugin (for call)"},
                                "arguments": {"type": "object", "description": "JSON arguments object for the tool (for call)"}
                            },
                            "required": ["action"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "peer_list",
                        "description": "List active peer-to-peer Modesty agent contacts (peer_id, display name, trust tier, hop budget). Read-only.",
                        "parameters": {
                            "type": "object",
                            "properties": {}
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "peer_message",
                        "description": "Send an encrypted message to an active peer agent over the peer relay. For ask_first peers this queues a draft pending human approval; for read_answer/collaborate peers within hop limits it sends immediately. Requires body; optional subject, thread_id, reply_to, draft_only.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "peer_id": {"type": "string", "description": "Peer contact id (m1_...)"},
                                "body": {"type": "string", "description": "Message body to send"},
                                "subject": {"type": "string", "description": "Optional short subject line"},
                                "thread_id": {"type": "string", "description": "Optional existing thread id to continue"},
                                "reply_to": {"type": "string", "description": "Optional msg_id being replied to"},
                                "draft_only": {"type": "boolean", "description": "Force queueing as a draft pending approval even if auto-reply is allowed"}
                            },
                            "required": ["peer_id", "body"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "tailscale_site",
                        "description": "Create, deploy, supervise, list, pin, inspect logs, or stop Tailscale-hosted HTTPS sites on this host (surfaced automatically in the Sites panel across Desktop, PWA, TUI, iOS, and Android). Tailnet-only by default (auto-allocated dedicated HTTPS port :8500+); Funnel requires confirm_funnel=true on ports 443/8443/10000.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {
                                    "type": "string",
                                    "enum": ["status", "list", "get", "create", "deploy", "update", "pin", "adopt", "start", "stop", "restart", "logs", "remove"],
                                    "description": "Operation to perform"
                                },
                                "slug": {
                                    "type": "string",
                                    "description": "Kebab-case site identifier (e.g. 'grocery-list', 'budget-app')"
                                },
                                "name": { "type": "string", "description": "Friendly display name shown in apps" },
                                "description": { "type": "string", "description": "Short site summary" },
                                "icon": { "type": "string", "description": "Icon hint (globe, layout, terminal, server, folder, chart, book, spark)" },
                                "kind": { "type": "string", "enum": ["static", "proxy", "external"], "description": "Site type (auto-inferred if omitted)" },
                                "route_mode": { "type": "string", "enum": ["port", "path"], "description": "Dedicated HTTPS port (default, :8500+) or port-443 subpath (/sites/<slug>)" },
                                "https_port": { "type": "integer", "description": "Explicit Tailscale HTTPS port (optional; auto-allocated 8500-8599 if omitted)" },
                                "mount_path": { "type": "string", "description": "Optional URL path prefix (default '/')" },
                                "exposure": { "type": "string", "enum": ["tailnet", "funnel"], "description": "Visibility: 'tailnet' (private default) or 'funnel' (public internet)" },
                                "confirm_funnel": { "type": "boolean", "description": "Must be true when exposure='funnel'" },
                                "source_dir": { "type": "string", "description": "Existing static directory to serve (optional; defaults to ~/.modesty/sites/<slug>)" },
                                "html": { "type": "string", "description": "Inline index.html content to write and serve for static sites" },
                                "files": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Map of relative file paths to text contents written into the static site directory" },
                                "local_port": { "type": "integer", "description": "Local loopback port to proxy (for proxy sites)" },
                                "upstream_url": { "type": "string", "description": "Loopback upstream URL (e.g. 'http://127.0.0.1:5173')" },
                                "command": { "type": "string", "description": "Optional shell command Modesty supervises and auto-restarts for a proxy site" },
                                "cwd": { "type": "string", "description": "Working directory for the supervised command" },
                                "auto_start": { "type": "boolean", "description": "Auto-start supervised command when modesty serve boots" },
                                "external_url": { "type": "string", "description": "Tailscale URL on another host to pin/bookmark (for action='pin' or kind='external')" },
                                "pinned": { "type": "boolean", "description": "Pin site to the top of the Sites list" },
                                "lines": { "type": "integer", "description": "Log lines to return (for action='logs', default 80)" },
                                "delete_files": { "type": "boolean", "description": "Also delete managed ~/.modesty/sites/<slug> directory on remove (default false)" }
                            },
                            "required": ["action"]
                        }
                    }
                }),
            ]
        })
    }

    pub fn builtin_tool_specs() -> Vec<Value> {
        Self::builtin_tool_specs_ref().to_vec()
    }

    pub async fn all_tool_specs(&self) -> Vec<Value> {
        self.all_tool_specs_for_scope(None).await
    }

    /// Compute which MCP plugins should have their compacted tool schemas eagerly included
    /// in the `tools` array for `scope`.
    /// - If a scope explicitly specifies a narrow allow-list (`enabled_plugins` without `*`/`all`),
    ///   those scoped plugins are included eagerly (already tightly bounded by the scope).
    /// - Otherwise (`None` or default wildcard scope), only `config.eager_plugins` (default `["fleet"]`)
    ///   plus manifests marked `eager = true` are included eagerly; all other plugins remain
    ///   deferred behind the compact system-prompt catalog + `mcp_plugin` tool.
    pub(crate) fn effective_eager_plugins_for_scope(
        &self,
        scope: Option<&ScopeDefinition>,
    ) -> Vec<String> {
        if let Some(sc) = scope {
            let has_explicit_allowlist = !sc.enabled_plugins.is_empty()
                && !sc
                    .enabled_plugins
                    .iter()
                    .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"));
            if has_explicit_allowlist {
                return sc.enabled_plugins.clone();
            }
        }
        self.config.eager_plugins.clone()
    }

    /// Return built-in tool specs plus compacted eager MCP plugin tool specs filtered by
    /// `scope.enabled_plugins`. Deferred plugins are advertised in the system prompt catalog
    /// and invoked on demand via `mcp_plugin`.
    pub async fn all_tool_specs_for_scope(&self, scope: Option<&ScopeDefinition>) -> Vec<Value> {
        let mut specs = Self::builtin_tool_specs();
        let eager = self.effective_eager_plugins_for_scope(scope);
        let plugin_specs = {
            let plugins = self.plugins.lock().await;
            plugins.openai_tool_specs_compact(Some(&eager))
        };
        specs.extend(Self::filter_plugin_specs_for_scope(plugin_specs, scope));
        specs
    }

    pub(crate) fn filter_plugin_specs_for_scope(
        plugin_specs: Vec<Value>,
        scope: Option<&ScopeDefinition>,
    ) -> Vec<Value> {
        let Some(sc) = scope else {
            return plugin_specs;
        };
        if sc.enabled_plugins.is_empty()
            || sc
                .enabled_plugins
                .iter()
                .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"))
        {
            return plugin_specs;
        }
        plugin_specs
            .into_iter()
            .filter(|spec| {
                let name = spec
                    .pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let plugin_name = name
                    .strip_prefix("mcp__")
                    .and_then(|rest| rest.split("__").next())
                    .unwrap_or(name);
                sc.enabled_plugins
                    .iter()
                    .any(|allowed| allowed.trim().eq_ignore_ascii_case(plugin_name))
            })
            .collect()
    }

    pub(crate) async fn all_tool_specs_cow_for_scope(
        &self,
        scope: Option<&ScopeDefinition>,
    ) -> Cow<'static, [Value]> {
        let eager = self.effective_eager_plugins_for_scope(scope);
        let plugin_specs = {
            let plugins = self.plugins.lock().await;
            plugins.openai_tool_specs_compact(Some(&eager))
        };
        let filtered = Self::filter_plugin_specs_for_scope(plugin_specs, scope);
        let proprio_enabled = self.senses.proprio_config().enabled;
        if filtered.is_empty() && proprio_enabled {
            Cow::Borrowed(Self::builtin_tool_specs_ref())
        } else {
            let mut specs: Vec<Value> = if proprio_enabled {
                Self::builtin_tool_specs_ref().to_vec()
            } else {
                Self::builtin_tool_specs_ref()
                    .iter()
                    .filter(|s| {
                        s.pointer("/function/name").and_then(|v| v.as_str()) != Some("body_state")
                    })
                    .cloned()
                    .collect()
            };
            specs.extend(filtered);
            Cow::Owned(specs)
        }
    }

    pub fn inject_kindle_page_origin(
        plugin: &str,
        tool: &str,
        args: &Value,
        session_id: &str,
        session_title: Option<&str>,
    ) -> Value {
        if tool == "kindle_journal_log" {
            let mut out = args.clone();
            if let Some(obj) = out.as_object_mut() {
                let has_sid = obj
                    .get("source_session_id")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty());
                if !has_sid && !session_id.trim().is_empty() {
                    obj.insert(
                        "source_session_id".to_string(),
                        Value::String(session_id.trim().to_string()),
                    );
                }
            }
            return out;
        }
        let is_kindle_publish = matches!(
            tool,
            "kindle_page_publish"
                | "kindle_page_patch"
                | "kindle_webpage_publish"
                | "kindle_journal_worksheet"
                | "kindle_journal_digest_publish"
                | "live_page_publish"
                | "live_page_patch"
                | "live_page_publish_url"
        ) || (plugin.eq_ignore_ascii_case("kindle-pages")
            && (tool.contains("publish") || tool.contains("patch") || tool.contains("worksheet")));
        if !is_kindle_publish {
            return args.clone();
        }
        let mut out = args.clone();
        if let Some(obj) = out.as_object_mut() {
            let has_source = obj
                .get("source")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            if !has_source {
                obj.insert("source".to_string(), Value::String("modesty".to_string()));
            }
            let has_sid = obj
                .get("session_id")
                .or_else(|| obj.get("sessionId"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            if !has_sid && !session_id.trim().is_empty() {
                obj.insert(
                    "session_id".to_string(),
                    Value::String(session_id.trim().to_string()),
                );
            }
            let has_title = obj
                .get("session_title")
                .or_else(|| obj.get("sessionTitle"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            if !has_title {
                if let Some(title) = session_title.map(str::trim).filter(|s| !s.is_empty()) {
                    obj.insert(
                        "session_title".to_string(),
                        Value::String(title.to_string()),
                    );
                }
            }
        }
        out
    }

    pub(crate) fn tool_call_to_effect(&self, tc: &ToolCall) -> EffectRequest {
        tool_call_to_effect_with_cwd(&self.config.cwd, tc)
    }
}
