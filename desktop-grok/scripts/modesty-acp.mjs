#!/usr/bin/env node
/**
 * Modesty ACP (Agent Client Protocol) stdio bridge.
 *
 * Translates newline-delimited JSON-RPC 2.0 ACP calls from desktop-grok's
 * SessionManager directly to Modesty's live Rust HTTP/SSE daemon
 * (default: http://127.0.0.1:8790).
 */

import readline from "node:readline";
import { randomUUID } from "node:crypto";

const MODESTY_API = (
  process.env.MODESTY_API_URL || "http://127.0.0.1:8790"
).replace(/\/+$/, "");

const DEFAULT_CWD = process.env.MODESTY_CWD || process.cwd();
const PROTOCOL_VERSION = 1;

/** Pending outbound JSON-RPC requests sent by us to the client (e.g. requestPermission). */
const pendingClientRequests = new Map();
let outboundSeq = 0;

/** Active prompt AbortControllers keyed by sessionId. */
const activeTurns = new Map();

/** Cached model info from /api/status. */
let cachedModelId = "inkling2-mini";
let cachedContextTokens = 262144;

/** Local soft-deleted session ids (until backend adds DELETE /api/sessions/:id). */
const deletedSessions = new Set();
/** Local renamed session titles overlay. */
const renamedTitles = new Map();

function sendLine(obj) {
  process.stdout.write(`${JSON.stringify(obj)}\n`);
}

function sendResult(id, result) {
  sendLine({ jsonrpc: "2.0", id, result });
}

function sendError(id, code, message, data) {
  const err = { code, message };
  if (data !== undefined) err.data = data;
  sendLine({ jsonrpc: "2.0", id, error: err });
}

function sendNotification(method, params) {
  sendLine({ jsonrpc: "2.0", method, params });
}

function sendClientRequest(method, params) {
  const id = `modesty-req-${++outboundSeq}`;
  return new Promise((resolve, reject) => {
    pendingClientRequests.set(id, { resolve, reject });
    sendLine({ jsonrpc: "2.0", id, method, params });
  });
}

function buildModelState() {
  return {
    currentModelId: cachedModelId,
    availableModels: [
      {
        modelId: cachedModelId,
        name: `${cachedModelId} · Basalt TIR v4`,
        meta: {
          supportsReasoningEffort: false,
          totalContextTokens: cachedContextTokens,
        },
      },
    ],
  };
}

async function refreshStatus() {
  try {
    const res = await fetch(`${MODESTY_API}/api/status`);
    if (!res.ok) return null;
    const data = await res.json();
    const basalt = data?.basalt;
    if (basalt?.model) cachedModelId = String(basalt.model);
    if (typeof basalt?.ctx === "number" && basalt.ctx > 0) {
      cachedContextTokens = Math.floor(basalt.ctx);
    }
    return data;
  } catch {
    return null;
  }
}

async function syncAutoApprove(mode) {
  if (!mode) return;
  const enabled = mode === "always-approve";
  try {
    await fetch(`${MODESTY_API}/api/policy/auto-approve`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ enabled }),
    });
  } catch {
    // Non-fatal; daemon might be restarting.
  }
}

function mapToolKind(toolName) {
  const t = String(toolName || "").toLowerCase();
  if (t.includes("read") || t.includes("inspect") || t.includes("recall") || t.includes("probe") || t.includes("lookup")) {
    return "read";
  }
  if (t.includes("edit") || t.includes("write") || t.includes("patch") || t.includes("diff")) {
    return "edit";
  }
  if (t.includes("exec") || t.includes("shell") || t.includes("bash") || t.includes("test") || t.includes("rebuild") || t.includes("python")) {
    return "execute";
  }
  if (t.includes("search") || t.includes("grep") || t.includes("web")) {
    return "search";
  }
  if (t.includes("think") || t.includes("fork")) {
    return "think";
  }
  return "other";
}

function extractPromptText(blocks) {
  if (!Array.isArray(blocks)) return "";
  const parts = [];
  for (const block of blocks) {
    if (!block || typeof block !== "object") continue;
    if (block.type === "text" && typeof block.text === "string") {
      parts.push(block.text);
    } else if (block.type === "resource" && block.resource) {
      const uri = block.resource.uri || "attachment";
      if (typeof block.resource.text === "string") {
        parts.push(`\n[Attached file: ${uri}]\n${block.resource.text}`);
      } else {
        parts.push(`\n[Attached binary resource: ${uri}]`);
      }
    } else if (block.type === "resource_link") {
      parts.push(`\n[Referenced file: ${block.name || block.uri}]`);
    }
  }
  return parts.join("\n").trim();
}

function emitSessionUpdate(sessionId, update, meta) {
  const params = { sessionId, update };
  if (meta) params._meta = meta;
  sendNotification("session/update", params);
}

/**
 * Consume an SSE stream from Modesty (/api/chat or /api/approvals/:id/decide-stream).
 * Returns final TurnTrace (if any) and handles tool_call_pending interactively.
 */
async function consumeModestySse(sessionId, response, signal, state) {
  if (!response.ok || !response.body) {
    const errText = await response.text().catch(() => `HTTP ${response.status}`);
    throw new Error(`Modesty backend error (${response.status}): ${errText}`);
  }

  const reader = response.body.getReader();
  const decoder = new TextDecoder("utf-8");
  let buffer = "";

  const handleEvent = async (ev) => {
    if (!ev || typeof ev !== "object") return;
    const kind = ev.event;

    if (kind === "reasoning_delta") {
      if (typeof ev.text === "string" && ev.text.length > 0) {
        state.reasoningChars = (state.reasoningChars || 0) + ev.text.length;
        emitSessionUpdate(sessionId, {
          sessionUpdate: "agent_thought_chunk",
          content: { type: "text", text: ev.text },
        });
      }
      return;
    }

    if (kind === "content_delta") {
      if (typeof ev.text === "string" && ev.text.length > 0) {
        emitSessionUpdate(sessionId, {
          sessionUpdate: "agent_message_chunk",
          content: { type: "text", text: ev.text },
        });
      }
      return;
    }

    if (kind === "tir_hop") {
      const toolId = `tir-${++state.toolSeq}`;
      const ms =
        typeof ev.latency_ms === "number"
          ? `${ev.latency_ms.toFixed(1)}ms`
          : "";
      const summary = ev.summary ? `: ${ev.summary}` : "";
      const preview = ev.output_preview || "";
      emitSessionUpdate(sessionId, {
        sessionUpdate: "tool_call",
        toolCallId: toolId,
        title: `⚡ ${ev.tool || "tir"}${summary}${ms ? ` (${ms})` : ""}`,
        kind: mapToolKind(ev.tool),
        status: ev.ok === false ? "failed" : "completed",
        content: preview
          ? [{ type: "content", content: { type: "text", text: preview } }]
          : undefined,
      });
      return;
    }

    if (kind === "kv_rollback") {
      emitSessionUpdate(sessionId, {
        sessionUpdate: "agent_thought_chunk",
        content: {
          type: "text",
          text: `\n[KV rollback: reclaimed ${ev.tokens_reclaimed ?? 0} tokens after ${ev.tool ?? "tool"} error]\n`,
        },
      });
      return;
    }

    if (kind === "kv_fold") {
      emitSessionUpdate(sessionId, {
        sessionUpdate: "agent_thought_chunk",
        content: {
          type: "text",
          text: `\n[KV fold: compressed ${ev.hops_compressed ?? 0} hops, saved ${ev.tokens_saved ?? 0} tokens]\n`,
        },
      });
      return;
    }

    if (kind === "tool_call_progress") {
      const toolName = ev.tool || "tool";
      if (!state.draftToolId || state.draftToolName !== toolName) {
        state.draftToolId = `draft-${++state.toolSeq}`;
        state.draftToolName = toolName;
        emitSessionUpdate(sessionId, {
          sessionUpdate: "tool_call",
          toolCallId: state.draftToolId,
          title: `Drafting ${toolName} (${ev.bytes ?? 0} B)…`,
          kind: mapToolKind(toolName),
          status: "in_progress",
        });
      } else {
        emitSessionUpdate(sessionId, {
          sessionUpdate: "tool_call_update",
          toolCallId: state.draftToolId,
          title: `Drafting ${toolName} (${ev.bytes ?? 0} B)…`,
          status: "in_progress",
        });
      }
      return;
    }

    if (kind === "tool_executed") {
      const toolName = ev.tool || "tool";
      const ok = ev.outcome?.ok !== false;
      const outText =
        typeof ev.outcome?.output === "string"
          ? ev.outcome.output
          : JSON.stringify(ev.outcome ?? {}, null, 2);
      const useDraft = state.draftToolId && state.draftToolName === toolName;
      const toolId = useDraft ? state.draftToolId : `exec-${++state.toolSeq}`;
      state.draftToolId = null;
      state.draftToolName = null;
      emitSessionUpdate(sessionId, {
        sessionUpdate: useDraft ? "tool_call_update" : "tool_call",
        toolCallId: toolId,
        title: toolName,
        kind: mapToolKind(toolName),
        status: ok ? "completed" : "failed",
        content: outText
          ? [{ type: "content", content: { type: "text", text: outText } }]
          : undefined,
      });
      return;
    }

    if (kind === "tool_call_pending") {
      const approval = ev.approval || {};
      const approvalId = String(approval.id || randomUUID());
      const toolName = approval.tool_name || "action";
      const summary = approval.summary || `Approve ${toolName}`;

      // Clear any drafting indicator by reusing its card or starting a new pending card.
      const cardId =
        state.draftToolId && state.draftToolName === toolName
          ? state.draftToolId
          : `perm-${approvalId}`;
      state.draftToolId = null;
      state.draftToolName = null;

      emitSessionUpdate(sessionId, {
        sessionUpdate: "tool_call",
        toolCallId: cardId,
        title: summary,
        kind: mapToolKind(toolName),
        status: "pending",
        rawInput: approval.request ?? approval,
      });

      // Ask desktop-grok's PermissionModal (or auto-approve if client is in always-approve mode).
      const permResp = await sendClientRequest("session/request_permission", {
        sessionId,
        toolCall: {
          toolCallId: cardId,
          title: summary,
          kind: mapToolKind(toolName),
          rawInput: approval.request ?? approval,
        },
        options: [
          { optionId: "allow_once", name: "Approve", kind: "allow_once" },
          { optionId: "deny_once", name: "Deny", kind: "reject_once" },
        ],
      });

      const outcome = permResp?.outcome;
      const approved =
        outcome?.outcome === "selected" && outcome?.optionId === "allow_once";

      emitSessionUpdate(sessionId, {
        sessionUpdate: "tool_call_update",
        toolCallId: cardId,
        status: approved ? "in_progress" : "failed",
        content: approved
          ? undefined
          : [{ type: "content", content: { type: "text", text: "Denied by user." } }],
      });

      // Continue the Modesty turn via decide-stream!
      const contResp = await fetch(
        `${MODESTY_API}/api/approvals/${encodeURIComponent(approvalId)}/decide-stream`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ approve: approved }),
          signal,
        },
      );
      await consumeModestySse(sessionId, contResp, signal, state);
      return;
    }

    if (kind === "done") {
      if (ev.trace) state.lastTrace = ev.trace;
      return;
    }

    if (kind === "error") {
      throw new Error(ev.message || "Modesty backend error");
    }
  };

  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    buffer += decoder.decode(value, { stream: true });
    let start = 0;
    let idx;
    while ((idx = buffer.indexOf("\n\n", start)) !== -1) {
      const rawEvent = buffer.slice(start, idx);
      start = idx + 2;
      for (const line of rawEvent.split("\n")) {
        const trimmed = line.trim();
        if (!trimmed.startsWith("data:")) continue;
        const payload = trimmed.slice(5).trim();
        if (!payload) continue;
        let parsed;
        try {
          parsed = JSON.parse(payload);
        } catch {
          continue;
        }
        await handleEvent(parsed);
      }
    }
    if (start > 0) {
      buffer = buffer.slice(start);
    }
  }
}

async function handleRequest(msg) {
  const { id, method, params = {} } = msg;

  try {
    if (method === "initialize") {
      await refreshStatus();
      sendResult(id, {
        protocolVersion: PROTOCOL_VERSION,
        agentInfo: { name: "modesty", version: "0.2.0" },
        agentCapabilities: { loadSession: true },
        _meta: { modelState: buildModelState() },
      });
      return;
    }

    if (method === "_x.ai/session/list" || method === "session/list") {
      const res = await fetch(`${MODESTY_API}/api/sessions`);
      const list = res.ok ? await res.json() : [];
      const sessions = (Array.isArray(list) ? list : [])
        .filter((s) => s?.id && !deletedSessions.has(String(s.id)))
        .map((s) => {
          const sid = String(s.id);
          const title = renamedTitles.get(sid) ?? String(s.title || "");
          return {
            sessionId: sid,
            title,
            summary: title,
            cwd: DEFAULT_CWD,
            updatedAt: String(s.updated_at || new Date().toISOString()),
            createdAt: String(s.updated_at || new Date().toISOString()),
            modelId: cachedModelId,
            numMessages:
              typeof s.message_count === "number" ? s.message_count : undefined,
          };
        });
      sendResult(id, { sessions });
      return;
    }

    if (
      method === "_x.ai/session/search" ||
      method === "x.ai/session/search"
    ) {
      const q = String(params.query || "").trim();
      const res = await fetch(
        `${MODESTY_API}/api/sessions?q=${encodeURIComponent(q)}`,
      );
      const list = res.ok ? await res.json() : [];
      const results = (Array.isArray(list) ? list : [])
        .filter((s) => s?.id && !deletedSessions.has(String(s.id)))
        .map((s) => ({
          sessionId: String(s.id),
          cwd: DEFAULT_CWD,
          summary: renamedTitles.get(String(s.id)) ?? String(s.title || ""),
          updatedAt: String(s.updated_at || new Date().toISOString()),
          score: 1,
          matchedFields: ["title"],
        }));
      sendResult(id, { results, bootstrapping: false });
      return;
    }

    if (method === "_x.ai/git/worktree/list") {
      sendResult(id, []);
      return;
    }

    if (
      method === "_x.ai/session/rename" ||
      method === "x.ai/session/rename"
    ) {
      const sid = String(params.sessionId || "");
      const title = String(params.title || "").trim();
      if (sid && title) {
        renamedTitles.set(sid, title);
        await fetch(`${MODESTY_API}/api/sessions/${encodeURIComponent(sid)}`, {
          method: "PATCH",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ title }),
        }).catch(() => {});
      }
      sendResult(id, { ok: true, title });
      return;
    }

    if (
      method === "_x.ai/session/delete" ||
      method === "x.ai/session/delete" ||
      method === "session/delete"
    ) {
      const sid = String(params.sessionId || "");
      if (sid) {
        deletedSessions.add(sid);
        await fetch(`${MODESTY_API}/api/sessions/${encodeURIComponent(sid)}`, {
          method: "DELETE",
        }).catch(() => {});
      }
      sendResult(id, { ok: true });
      return;
    }

    if (method === "session/new") {
      const [, , res] = await Promise.all([
        refreshStatus(),
        params._meta?.permission_mode
          ? syncAutoApprove(params._meta.permission_mode)
          : Promise.resolve(),
        fetch(`${MODESTY_API}/api/sessions`, { method: "POST" }),
      ]);
      if (!res.ok) {
        throw new Error(`Failed to create Modesty session (HTTP ${res.status})`);
      }
      const created = await res.json();
      sendResult(id, {
        sessionId: String(created.id),
        models: buildModelState(),
      });
      return;
    }

    if (method === "session/load") {
      const sid = String(params.sessionId || "");
      if (!sid) throw new Error("Missing sessionId");
      const [, , res] = await Promise.all([
        refreshStatus(),
        params._meta?.permission_mode
          ? syncAutoApprove(params._meta.permission_mode)
          : Promise.resolve(),
        fetch(`${MODESTY_API}/api/sessions/${encodeURIComponent(sid)}/messages`),
      ]);
      const msgs = res.ok ? await res.json() : [];
      if (Array.isArray(msgs)) {
        for (const m of msgs) {
          if (!m || m.role === "system") continue;
          const content = typeof m.content === "string" ? m.content : "";
          const reasoning =
            typeof m.reasoning_content === "string"
              ? m.reasoning_content
              : typeof m.reasoning === "string"
                ? m.reasoning
                : "";
          if (m.role === "user") {
            if (content) {
              emitSessionUpdate(
                sid,
                {
                  sessionUpdate: "user_message_chunk",
                  content: { type: "text", text: content },
                },
                { isReplay: true },
              );
            }
          } else if (m.role === "assistant") {
            if (reasoning) {
              emitSessionUpdate(
                sid,
                {
                  sessionUpdate: "agent_thought_chunk",
                  content: { type: "text", text: reasoning },
                },
                { isReplay: true },
              );
            }
            if (content) {
              emitSessionUpdate(
                sid,
                {
                  sessionUpdate: "agent_message_chunk",
                  content: { type: "text", text: content },
                },
                { isReplay: true },
              );
            }
          } else if (m.role === "tool") {
            emitSessionUpdate(
              sid,
              {
                sessionUpdate: "tool_call",
                toolCallId: `replay-${randomUUID().slice(0, 8)}`,
                title: m.name || "tool",
                kind: mapToolKind(m.name),
                status: "completed",
                content: content
                  ? [{ type: "content", content: { type: "text", text: content } }]
                  : undefined,
              },
              { isReplay: true },
            );
          }
        }
      }
      sendResult(id, { models: buildModelState() });
      return;
    }

    if (method === "session/set_model") {
      if (typeof params.modelId === "string" && params.modelId.trim()) {
        cachedModelId = params.modelId.trim();
      }
      sendResult(id, { models: buildModelState() });
      return;
    }

    if (method === "session/prompt") {
      const sid = String(params.sessionId || "");
      const text = extractPromptText(params.prompt);
      if (!sid) throw new Error("Missing sessionId");
      if (!text) throw new Error("Empty prompt");

      const controller = new AbortController();
      activeTurns.set(sid, controller);
      const state = {
        toolSeq: 0,
        draftToolId: null,
        draftToolName: null,
        lastTrace: null,
        reasoningChars: 0,
      };

      try {
        const res = await fetch(`${MODESTY_API}/api/chat`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ session_id: sid, message: text }),
          signal: controller.signal,
        });
        await consumeModestySse(sid, res, controller.signal, state);

        const tr = state.lastTrace;
        const inputTokens = tr?.prompt_tokens ?? 0;
        const outputTokens = tr?.completion_tokens ?? 0;
        const totalTokens = inputTokens + outputTokens;

        sendResult(id, {
          stopReason: "end_turn",
          _meta: {
            modelId: cachedModelId,
            inputTokens,
            outputTokens,
            totalTokens: totalTokens > 0 ? totalTokens : undefined,
            reasoningTokens:
              tr?.reasoning_tokens ?? Math.round((state.reasoningChars || 0) / 4),
            cachedReadTokens: tr?.cached_prompt_tokens ?? 0,
          },
        });
      } catch (err) {
        if (controller.signal.aborted) {
          sendResult(id, { stopReason: "cancelled" });
        } else {
          throw err;
        }
      } finally {
        if (activeTurns.get(sid) === controller) {
          activeTurns.delete(sid);
        }
      }
      return;
    }

    sendError(id, -32601, `Method not found: ${method}`);
  } catch (err) {
    sendError(
      id,
      -32000,
      err instanceof Error ? err.message : String(err),
    );
  }
}

function handleNotification(msg) {
  const { method, params = {} } = msg;
  if (method === "session/cancel") {
    const sid = String(params.sessionId || "");
    const ctrl = activeTurns.get(sid);
    if (ctrl) {
      ctrl.abort();
      activeTurns.delete(sid);
    }
    return;
  }
  if (method === "x.ai/yolo_mode_changed") {
    const mode =
      params.permission_mode ||
      (params.yolo_mode ? "always-approve" : "auto");
    void syncAutoApprove(mode);
  }
}

const rl = readline.createInterface({
  input: process.stdin,
  crlfDelay: Infinity,
});

let stdinClosed = false;
let inFlightRequests = 0;

function maybeExit() {
  if (stdinClosed && inFlightRequests === 0) {
    process.exit(0);
  }
}

rl.on("line", (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let msg;
  try {
    msg = JSON.parse(trimmed);
  } catch {
    return;
  }

  // Response to an outbound request we sent (e.g. session/request_permission)
  if (msg.id !== undefined && msg.method === undefined) {
    const pending = pendingClientRequests.get(msg.id);
    if (pending) {
      pendingClientRequests.delete(msg.id);
      if (msg.error) {
        pending.reject(new Error(msg.error.message || "Client request failed"));
      } else {
        pending.resolve(msg.result);
      }
    }
    return;
  }

  // Inbound request (expects response)
  if (msg.id !== undefined && msg.method !== undefined) {
    inFlightRequests += 1;
    void handleRequest(msg).finally(() => {
      inFlightRequests -= 1;
      maybeExit();
    });
    return;
  }

  // Inbound notification
  if (msg.method !== undefined) {
    handleNotification(msg);
  }
});

rl.on("close", () => {
  stdinClosed = true;
  if (inFlightRequests === 0) {
    for (const ctrl of activeTurns.values()) ctrl.abort();
    process.exit(0);
  }
});
