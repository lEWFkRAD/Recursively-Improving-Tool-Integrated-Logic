import { useCallback, useEffect, useState } from "react";

type EffectDecision = "Allow" | "Ask" | "Deny";

type ModestySettingsPayload = {
  base_url: string;
  model: string;
  tir_mode: string;
  cwd: string;
  system_prompt: string;
  auto_approve: boolean;
  policy: {
    auto_apply_verified_diff: boolean;
    write_file: EffectDecision;
    exec_command: EffectDecision;
    plugin_tool: EffectDecision;
    send_message: EffectDecision;
    allowed_workspaces: string[];
    deny_command_patterns: string[];
  };
};

type GatewayStatus = {
  telegram?: {
    running?: boolean;
    bot_username?: string | null;
    last_error?: string | null;
    token_configured?: boolean;
  };
};

type RsiScorecard = {
  total_turns?: number;
  total_tir_hops?: number;
  median_decode_tok_s?: number;
  avg_ttft_ms?: number;
  total_kv_rollbacks?: number;
  total_kv_folds?: number;
  total_kv_tokens_saved?: number;
  tir_efficiency_pct?: number;
  kv_cache_hit_pct?: number;
  anomalous_turns?: number;
  anomaly_counts?: Array<[string, number]>;
};

type StatusPayload = {
  basalt?: {
    loaded?: boolean;
    model?: string;
    ctx?: number;
    vram_used_mib?: number;
    vram_total_mib?: number;
    temp_c?: number;
    reachable?: boolean;
  };
  auto_approve?: boolean;
};

type MemorySnapshotPayload = {
  soul: string;
  memory: string;
  user: string;
  data_dir: string;
  hindsight?: {
    url: string;
    bank: string;
    auto_retain: boolean;
    healthy: boolean;
    database: string;
  };
};

type PluginsPayload = {
  manifests?: Array<{ name: string; description?: string; enabled?: boolean }>;
  tools?: Array<{ plugin: string; name: string; qualified_name: string }>;
};

async function apiReq<T>(
  path: string,
  opts?: { method?: string; body?: unknown },
): Promise<{ ok: boolean; data?: T; error?: string }> {
  if (window.grok?.modestyRequest) {
    const res = await window.grok.modestyRequest(path, opts);
    return {
      ok: res.ok,
      data: res.data as T | undefined,
      error: res.error,
    };
  }
  return { ok: false, error: "Modesty IPC bridge unavailable" };
}

export function ModestySettings() {
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [banner, setBanner] = useState<{ text: string; error?: boolean } | null>(
    null,
  );

  const [status, setStatus] = useState<StatusPayload | null>(null);
  const [gateways, setGateways] = useState<GatewayStatus | null>(null);
  const [rsi, setRsi] = useState<RsiScorecard | null>(null);
  const [secrets, setSecrets] = useState<string[]>([]);
  const [plugins, setPlugins] = useState<PluginsPayload | null>(null);
  const [memSnap, setMemSnap] = useState<MemorySnapshotPayload | null>(null);
  const [soulText, setSoulText] = useState("");
  const [memoryText, setMemoryText] = useState("");
  const [userText, setUserText] = useState("");
  const [memTab, setMemTab] = useState<"soul" | "memory" | "user">("soul");
  const [savingMem, setSavingMem] = useState(false);

  // Editable runtime & policy fields
  const [baseUrl, setBaseUrl] = useState("http://127.0.0.1:8010/v1");
  const [model, setModel] = useState("inkling2-mini");
  const [tirMode, setTirMode] = useState("kernel_merge");
  const [cwd, setCwd] = useState("");
  const [systemPrompt, setSystemPrompt] = useState("");
  const [autoApprove, setAutoApprove] = useState(false);
  const [autoApplyDiff, setAutoApplyDiff] = useState(true);
  const [writePolicy, setWritePolicy] = useState<EffectDecision>("Ask");
  const [execPolicy, setExecPolicy] = useState<EffectDecision>("Ask");
  const [pluginPolicy, setPluginPolicy] = useState<EffectDecision>("Ask");
  const [sendPolicy, setSendPolicy] = useState<EffectDecision>("Ask");

  // Vault add form
  const [secScope, setSecScope] = useState("");
  const [secName, setSecName] = useState("");
  const [secValue, setSecValue] = useState("");

  const loadAll = useCallback(async () => {
    setLoading(true);
    try {
      const [cfgRes, stRes, gwRes, secRes, rsiRes, memRes, plgRes] =
        await Promise.all([
          apiReq<ModestySettingsPayload>("/api/settings"),
          apiReq<StatusPayload>("/api/status"),
          apiReq<GatewayStatus>("/api/gateways"),
          apiReq<{ handles?: string[] }>("/api/secrets"),
          apiReq<RsiScorecard>("/api/rsi"),
          apiReq<MemorySnapshotPayload>("/api/memory"),
          apiReq<PluginsPayload>("/api/plugins"),
        ]);
      if (cfgRes.ok && cfgRes.data) {
        const c = cfgRes.data;
        setBaseUrl(c.base_url || "http://127.0.0.1:8010/v1");
        setModel(c.model || "inkling2-mini");
        setTirMode(c.tir_mode || "kernel_merge");
        setCwd(c.cwd || "");
        setSystemPrompt(c.system_prompt || "");
        setAutoApprove(Boolean(c.auto_approve));
        if (c.policy) {
          setAutoApplyDiff(Boolean(c.policy.auto_apply_verified_diff));
          setWritePolicy(c.policy.write_file || "Ask");
          setExecPolicy(c.policy.exec_command || "Ask");
          setPluginPolicy(c.policy.plugin_tool || "Ask");
          setSendPolicy(c.policy.send_message || "Ask");
        }
      }
      if (stRes.ok && stRes.data) setStatus(stRes.data);
      if (gwRes.ok && gwRes.data) setGateways(gwRes.data);
      if (secRes.ok && secRes.data?.handles) setSecrets(secRes.data.handles);
      if (rsiRes.ok && rsiRes.data) setRsi(rsiRes.data);
      if (memRes.ok && memRes.data) {
        setMemSnap(memRes.data);
        setSoulText(memRes.data.soul || "");
        setMemoryText(memRes.data.memory || "");
        setUserText(memRes.data.user || "");
      }
      if (plgRes.ok && plgRes.data) setPlugins(plgRes.data);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  async function saveRuntimeAndPolicy() {
    setSaving(true);
    setBanner(null);
    try {
      const res = await apiReq<{ ok?: boolean; restart_needed?: boolean }>(
        "/api/settings",
        {
          method: "POST",
          body: {
            base_url: baseUrl.trim(),
            model: model.trim(),
            tir_mode: tirMode.trim(),
            cwd: cwd.trim(),
            system_prompt: systemPrompt,
            auto_approve: autoApprove,
            auto_apply_verified_diff: autoApplyDiff,
            write_file: writePolicy,
            exec_command: execPolicy,
            plugin_tool: pluginPolicy,
            send_message: sendPolicy,
          },
        },
      );
      if (!res.ok) {
        setBanner({ text: res.error || "Failed to save settings", error: true });
      } else {
        setBanner({
          text: res.data?.restart_needed
            ? "Saved to ~/.modesty/config.toml (restart modesty.service for URL/model/CWD changes)."
            : "Saved live to Modesty & ~/.modesty/config.toml.",
        });
      }
    } finally {
      setSaving(false);
    }
  }

  async function toggleAutoApproveImmediate(next: boolean) {
    setAutoApprove(next);
    const res = await apiReq("/api/policy/auto-approve", {
      method: "POST",
      body: { enabled: next },
    });
    if (res.ok) {
      setBanner({
        text: next
          ? "Global Auto-Approval enabled (non-denied actions run automatically)."
          : "Manual Approval enabled (mutating actions ask before running).",
      });
    }
  }

  async function toggleTelegram(start: boolean) {
    setBanner(null);
    const endpoint = start
      ? "/api/gateways/telegram/start"
      : "/api/gateways/telegram/stop";
    const res = await apiReq(endpoint, { method: "POST" });
    if (!res.ok) {
      setBanner({
        text: res.error || "Could not toggle Telegram gateway",
        error: true,
      });
    } else {
      setBanner({
        text: start ? "Telegram gateway started." : "Telegram gateway stopped.",
      });
      await loadAll();
    }
  }

  async function addSecret() {
    if (!secScope.trim() || !secName.trim() || !secValue) return;
    setBanner(null);
    const res = await apiReq<{ handle?: string }>("/api/secrets", {
      method: "POST",
      body: { scope: secScope.trim(), name: secName.trim(), value: secValue },
    });
    if (!res.ok) {
      setBanner({ text: res.error || "Failed to store secret", error: true });
      return;
    }
    setSecScope("");
    setSecName("");
    setSecValue("");
    setBanner({ text: `Stored encrypted handle ${res.data?.handle || ""}` });
    await loadAll();
  }

  async function removeSecret(handle: string) {
    const clean = handle.replace(/^secret:\/\//, "");
    const [scope, ...rest] = clean.split("/");
    const name = rest.join("/");
    if (!scope || !name) return;
    const res = await apiReq(
      `/api/secrets/${encodeURIComponent(scope)}/${encodeURIComponent(name)}`,
      { method: "DELETE" },
    );
    if (res.ok) {
      setBanner({ text: `Removed ${handle}` });
      await loadAll();
    }
  }

  async function saveMemoryFiles() {
    setSavingMem(true);
    setBanner(null);
    try {
      const res = await apiReq<MemorySnapshotPayload>("/api/memory", {
        method: "POST",
        body: { soul: soulText, memory: memoryText, user: userText },
      });
      if (!res.ok) {
        setBanner({ text: res.error || "Failed to save memory files", error: true });
      } else {
        if (res.data) setMemSnap(res.data);
        setBanner({
          text: "Saved SOUL.md, MEMORY.md, and USER.md (hot-loaded on next turn).",
        });
      }
    } finally {
      setSavingMem(false);
    }
  }

  async function exportRsi() {
    setBanner(null);
    const res = await apiReq<{
      exported_traces?: number;
      dataset_path?: string;
    }>("/api/rsi/export", { method: "POST" });
    if (!res.ok) {
      setBanner({ text: res.error || "RSI export failed", error: true });
    } else {
      setBanner({
        text: `Exported ${res.data?.exported_traces ?? 0} traces → ${res.data?.dataset_path ?? "~/.modesty/rsi-export.jsonl"}`,
      });
    }
  }

  const basalt = status?.basalt;
  const tg = gateways?.telegram;

  return (
    <section className="settings-section modesty-settings-stack">
      {banner ? (
        <div
          className={`modesty-status-banner${banner.error ? " is-error" : ""}`}
        >
          {banner.text}
        </div>
      ) : null}

      <div className="modesty-settings-heading">Live Basalt & Daemon Status</div>
      <div className="settings-card">
        <div className="settings-row">
          <div className="settings-row-text">
            <div className="settings-row-label">
              {basalt?.model || model} · {tirMode}
            </div>
            <div className="settings-row-hint">
              {loading
                ? "Querying local Modesty daemon (127.0.0.1:8790)…"
                : basalt?.reachable
                  ? `VRAM ${Math.round(basalt.vram_used_mib ?? 0)} / ${Math.round(basalt.vram_total_mib ?? 0)} MiB · ${Math.round(basalt.temp_c ?? 0)}°C · ${((basalt.ctx ?? 262144) / 1024).toFixed(0)}K ctx`
                  : "Basalt status unavailable — check modesty.service"}
            </div>
          </div>
          <div className="modesty-btn-row">
            <span className={`modesty-pill${basalt?.reachable ? " is-ok" : ""}`}>
              {basalt?.reachable ? "Online" : "Offline"}
            </span>
            <button
              type="button"
              className="modesty-btn"
              onClick={() => void loadAll()}
              disabled={loading}
            >
              Refresh
            </button>
          </div>
        </div>
      </div>

      <div className="modesty-settings-heading">Soul, Memory & Hindsight</div>
      <div className="settings-card">
        <div className="settings-row">
          <div className="settings-row-text">
            <div className="settings-row-label">
              Hindsight Memory ({memSnap?.hindsight?.bank || "hermes"})
            </div>
            <div className="settings-row-hint">
              {memSnap?.hindsight?.url || "http://127.0.0.1:9177"} · GPU `kb_recall` + direct recall/retain/reflect
              {memSnap?.hindsight?.auto_retain ? " · auto-retain ON" : ""}
            </div>
          </div>
          <span
            className={`modesty-pill${memSnap?.hindsight?.healthy ? " is-ok" : ""}`}
          >
            {memSnap?.hindsight?.healthy ? "Connected" : "Offline"}
          </span>
        </div>

        <div className="modesty-field-row">
          <div className="modesty-btn-row">
            {(
              [
                ["soul", "SOUL.md"],
                ["memory", "MEMORY.md"],
                ["user", "USER.md"],
              ] as const
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                className={`modesty-btn${memTab === id ? " modesty-btn-primary" : ""}`}
                onClick={() => setMemTab(id)}
              >
                {label}
              </button>
            ))}
          </div>
          <textarea
            className="modesty-textarea"
            style={{ minHeight: "150px" }}
            value={
              memTab === "soul"
                ? soulText
                : memTab === "memory"
                  ? memoryText
                  : userText
            }
            onChange={(e) => {
              const v = e.target.value;
              if (memTab === "soul") setSoulText(v);
              else if (memTab === "memory") setMemoryText(v);
              else setUserText(v);
            }}
          />
          <div className="settings-row" style={{ padding: 0, border: "none" }}>
            <div className="settings-row-hint">
              Stored in {memSnap?.data_dir || "~/.modesty"}/ and hot-loaded on every turn.
            </div>
            <button
              type="button"
              className="modesty-btn modesty-btn-primary"
              onClick={() => void saveMemoryFiles()}
              disabled={savingMem}
            >
              {savingMem ? "Saving…" : "Save Memory Files"}
            </button>
          </div>
        </div>
      </div>

      <div className="modesty-settings-heading">Connected MCP Plugins (Kindle Pages, etc.)</div>
      <div className="settings-card">
        {!plugins?.manifests?.length ? (
          <div className="settings-row">
            <div className="settings-row-hint">
              No MCP plugins loaded from ~/.modesty/plugins/.
            </div>
          </div>
        ) : (
          plugins.manifests.map((m) => {
            const count = (plugins.tools || []).filter(
              (t) => t.plugin === m.name,
            ).length;
            return (
              <div className="settings-row" key={m.name}>
                <div className="settings-row-text">
                  <div className="settings-row-label">{m.name}</div>
                  <div className="settings-row-hint">
                    {m.description || `${count} tool(s) active`}
                  </div>
                </div>
                <span className={`modesty-pill${count > 0 ? " is-ok" : ""}`}>
                  {count} tool{count === 1 ? "" : "s"}
                </span>
              </div>
            );
          })
        )}
      </div>

      <div className="modesty-settings-heading">Approvals & Safety Policy</div>
      <div className="settings-card">
        <div className="settings-row">
          <div className="settings-row-text">
            <div className="settings-row-label">Global Auto-Approval (Auto-Exec)</div>
            <div className="settings-row-hint">
              Automatically approve non-denied tool actions (hard-deny safety patterns always remain blocked).
            </div>
          </div>
          <input
            type="checkbox"
            checked={autoApprove}
            onChange={(e) => void toggleAutoApproveImmediate(e.target.checked)}
          />
        </div>

        <div className="settings-row">
          <div className="settings-row-text">
            <div className="settings-row-label">Auto-apply verified sandbox diffs</div>
            <div className="settings-row-hint">
              Automatically apply patches verified by Basalt sandbox tests.
            </div>
          </div>
          <input
            type="checkbox"
            checked={autoApplyDiff}
            onChange={(e) => setAutoApplyDiff(e.target.checked)}
          />
        </div>

        {(
          [
            ["Write / Edit Files", writePolicy, setWritePolicy],
            ["Shell Execution (exec)", execPolicy, setExecPolicy],
            ["Plugin / MCP Tools", pluginPolicy, setPluginPolicy],
            ["Outbound Messages", sendPolicy, setSendPolicy],
          ] as const
        ).map(([label, val, setter]) => (
          <div className="settings-row" key={label}>
            <div className="settings-row-text">
              <div className="settings-row-label">{label}</div>
            </div>
            <select
              className="settings-select"
              value={val}
              onChange={(e) => setter(e.target.value as EffectDecision)}
            >
              <option value="Allow">Allow</option>
              <option value="Ask">Ask</option>
              <option value="Deny">Deny</option>
            </select>
          </div>
        ))}
      </div>

      <div className="modesty-settings-heading">Runtime & System Prompt</div>
      <div className="settings-card">
        <div className="modesty-field-row">
          <div className="settings-row-label">Basalt Base URL</div>
          <input
            className="modesty-input"
            value={baseUrl}
            onChange={(e) => setBaseUrl(e.target.value)}
          />
        </div>
        <div className="modesty-field-row">
          <div className="settings-row-label">Model & TIR Mode</div>
          <div className="modesty-btn-row">
            <input
              className="modesty-input"
              style={{ flex: 1 }}
              value={model}
              onChange={(e) => setModel(e.target.value)}
              placeholder="inkling2-mini"
            />
            <select
              className="settings-select"
              value={tirMode}
              onChange={(e) => setTirMode(e.target.value)}
            >
              <option value="kernel_merge">kernel_merge</option>
              <option value="standard">standard</option>
              <option value="off">off</option>
            </select>
          </div>
        </div>
        <div className="modesty-field-row">
          <div className="settings-row-label">Default Workspace Path</div>
          <input
            className="modesty-input"
            value={cwd}
            onChange={(e) => setCwd(e.target.value)}
          />
        </div>
        <div className="modesty-field-row">
          <div className="settings-row-label">System Prompt</div>
          <textarea
            className="modesty-textarea"
            value={systemPrompt}
            onChange={(e) => setSystemPrompt(e.target.value)}
          />
        </div>
        <div className="settings-row">
          <div className="settings-row-hint">
            Persists to ~/.modesty/config.toml and updates live runtime state.
          </div>
          <button
            type="button"
            className="modesty-btn modesty-btn-primary"
            onClick={() => void saveRuntimeAndPolicy()}
            disabled={saving}
          >
            {saving ? "Saving…" : "Save Modesty Config"}
          </button>
        </div>
      </div>

      <div className="modesty-settings-heading">Telegram Gateway</div>
      <div className="settings-card">
        <div className="settings-row">
          <div className="settings-row-text">
            <div className="settings-row-label">
              {tg?.bot_username ? `@${tg.bot_username}` : "Telegram Bot"}
            </div>
            <div className="settings-row-hint">
              {tg?.running
                ? "Running (always-auto approval active on Telegram)"
                : tg?.last_error || "Stopped"}
            </div>
          </div>
          <div className="modesty-btn-row">
            <span className={`modesty-pill${tg?.running ? " is-ok" : ""}`}>
              {tg?.running ? "Active" : "Stopped"}
            </span>
            <button
              type="button"
              className="modesty-btn"
              onClick={() => void toggleTelegram(!tg?.running)}
            >
              {tg?.running ? "Stop" : "Start"}
            </button>
          </div>
        </div>
      </div>

      <div className="modesty-settings-heading">Encrypted Secret Vault</div>
      <div className="settings-card">
        {secrets.length === 0 ? (
          <div className="settings-row">
            <div className="settings-row-hint">No encrypted handles stored.</div>
          </div>
        ) : (
          secrets.map((handle) => (
            <div className="modesty-vault-row" key={handle}>
              <span>{handle}</span>
              <button
                type="button"
                className="modesty-btn modesty-btn-danger"
                onClick={() => void removeSecret(handle)}
              >
                Remove
              </button>
            </div>
          ))
        )}
        <div className="modesty-inline-form">
          <input
            className="modesty-input"
            placeholder="scope"
            value={secScope}
            onChange={(e) => setSecScope(e.target.value)}
          />
          <input
            className="modesty-input"
            placeholder="name"
            value={secName}
            onChange={(e) => setSecName(e.target.value)}
          />
          <input
            className="modesty-input"
            type="password"
            placeholder="secret value"
            value={secValue}
            onChange={(e) => setSecValue(e.target.value)}
          />
          <button
            type="button"
            className="modesty-btn modesty-btn-primary"
            onClick={() => void addSecret()}
          >
            Store
          </button>
        </div>
      </div>

      <div className="modesty-settings-heading">Active Closed-Loop RSI & Telemetry</div>
      <div className="settings-card">
        <div className="modesty-kpi-grid">
          <div className="modesty-kpi">
            <div className="modesty-kpi-label">Recorded Turns</div>
            <div className="modesty-kpi-val">{rsi?.total_turns ?? 0}</div>
          </div>
          <div className="modesty-kpi">
            <div className="modesty-kpi-label">Native TIR Hops</div>
            <div className="modesty-kpi-val">{rsi?.total_tir_hops ?? 0}</div>
          </div>
          <div className="modesty-kpi">
            <div className="modesty-kpi-label">Median Decode</div>
            <div className="modesty-kpi-val">
              {rsi?.median_decode_tok_s
                ? `${Math.round(rsi.median_decode_tok_s)} tok/s`
                : "—"}
            </div>
          </div>
          <div className="modesty-kpi">
            <div className="modesty-kpi-label">TIR Efficiency</div>
            <div className="modesty-kpi-val">
              {typeof rsi?.tir_efficiency_pct === "number"
                ? `${rsi.tir_efficiency_pct.toFixed(1)}%`
                : "—"}
            </div>
          </div>
          <div className="modesty-kpi">
            <div className="modesty-kpi-label">KV Cache Hit</div>
            <div className="modesty-kpi-val">
              {typeof rsi?.kv_cache_hit_pct === "number"
                ? `${rsi.kv_cache_hit_pct.toFixed(1)}%`
                : "—"}
            </div>
          </div>
          <div className="modesty-kpi">
            <div className="modesty-kpi-label">Anomalous Turns</div>
            <div className="modesty-kpi-val">{rsi?.anomalous_turns ?? 0}</div>
          </div>
        </div>
        {rsi?.anomaly_counts && rsi.anomaly_counts.length > 0 ? (
          <div className="settings-row">
            <div className="settings-row-text">
              <div className="settings-row-label">Auto-Tagged Diagnostic Signals</div>
              <div className="settings-row-hint">
                {rsi.anomaly_counts
                  .map(([tag, count]) => `${tag}: ${count}`)
                  .join(" · ")}
              </div>
            </div>
          </div>
        ) : null}
        <div className="settings-row">
          <div className="settings-row-hint">
            Export prioritizes anomalous and negative-feedback turns first for offline RSI training.
          </div>
          <button
            type="button"
            className="modesty-btn"
            onClick={() => void exportRsi()}
          >
            Export Prioritized JSONL
          </button>
        </div>
      </div>
    </section>
  );
}
