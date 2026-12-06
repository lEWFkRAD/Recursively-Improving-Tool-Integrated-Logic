"use strict";

/**
 * Persistent Multi-Tab Chromium 134 + Native CDP 1.3 Agent Browser Daemon for Modesty.
 *
 * Runs inside Electron's Chromium 134 engine with zero external downloads:
 * - Persistent browser profile & cookie/storage partition (~/.modesty/browser-profile)
 * - True multi-tab session manager (t1, t2, ...) with history, console & network logs
 * - Native Chrome DevTools Protocol 1.3 attached per tab (webContents.debugger) for
 *   trusted mouse/keyboard input, full-page/annotated screenshots, & JS evaluation
 * - Interactive DOM Accessibility Snapshot with stable @e1..@e120 element refs
 * - Strict SSRF protection across all navigations, redirects, subrequests, and popups
 * - Clean CAPTCHA / anti-bot gate detection (reports block, never attempts bypass)
 *
 * Protocol (--daemon mode):
 *   Reads one JSON request per line on stdin:  {"id": 1, "action": "...", ...}
 *   Writes one JSON response per line on stdout: __MODESTY_BROWSER_RESP__:{...}
 */

const dns = require("dns");
const fs = require("fs");
const os = require("os");
const path = require("path");
const readline = require("readline");
const { app, BrowserWindow, session } = require("electron");

const RESULT_PREFIX = "__MODESTY_BROWSER_RESULT__:";
const DAEMON_PREFIX = "__MODESTY_BROWSER_RESP__:";
const NAV_TIMEOUT_MS = 25000;
const STDIN_TIMEOUT_MS = 5000;
const MAX_TABS = 12;
const MAX_CONSOLE_LOGS = 120;
const MAX_NET_ERRORS = 80;
const USER_AGENT =
  "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

const IS_DAEMON = process.argv.includes("--daemon");
const PROFILE_DIR =
  process.env.MODESTY_BROWSER_PROFILE_DIR ||
  path.join(os.homedir(), ".modesty", "browser-profile");

try {
  fs.mkdirSync(PROFILE_DIR, { recursive: true, mode: 0o700 });
  try { fs.chmodSync(PROFILE_DIR, 0o700); } catch {}
  app.setPath("userData", PROFILE_DIR);
} catch {
  // fall back to default userData if profile dir cannot be created
}

app.disableHardwareAcceleration();
app.commandLine.appendSwitch("disable-gpu");
app.commandLine.appendSwitch("disable-dev-shm-usage");
app.commandLine.appendSwitch("mute-audio");
app.commandLine.appendSwitch("disable-background-timer-throttling");
app.commandLine.appendSwitch("disable-renderer-backgrounding");

function emitSingle(obj) {
  process.stdout.write(`${RESULT_PREFIX}${JSON.stringify(obj)}\n`);
}

function emitDaemon(id, obj) {
  process.stdout.write(`${DAEMON_PREFIX}${JSON.stringify({ id, ...obj })}\n`);
}

function sleep(ms) {
  const clamped = Math.max(0, Math.min(Number(ms) || 0, 20000));
  return new Promise((resolve) => setTimeout(resolve, clamped));
}

// ── Strict SSRF Validation ──────────────────────────────────────────────────

function checkIpv4Octets(octets, allowLocalhost, rawHost) {
  if (octets.length !== 4 || octets.some((n) => !Number.isInteger(n) || n < 0 || n > 255)) {
    return `Invalid IPv4 address: ${rawHost}`;
  }
  const [a, b] = octets;
  if (a === 127) {
    return allowLocalhost ? null : "Loopback IPv4 blocked (set allow_localhost=true to permit)";
  }
  if (a === 0) return "Unspecified IPv4 blocked";
  if (a === 10) return "Private RFC1918 IPv4 (10/8) blocked";
  if (a === 172 && b >= 16 && b <= 31) return "Private RFC1918 IPv4 (172.16/12) blocked";
  if (a === 192 && b === 168) return "Private RFC1918 IPv4 (192.168/16) blocked";
  if (a === 169 && b === 254) return "Link-local/metadata IPv4 (169.254/16) blocked";
  if (a === 100 && b >= 64 && b <= 127) return "CGNAT IPv4 (100.64/10) blocked";
  if (a >= 224) return "Multicast/reserved IPv4 blocked";
  return null;
}

function parseIpv6Groups(rawHost) {
  let s = rawHost.toLowerCase();
  const pct = s.indexOf("%");
  if (pct !== -1) s = s.slice(0, pct);

  const lastColon = s.lastIndexOf(":");
  if (lastColon !== -1 && s.slice(lastColon + 1).includes(".")) {
    const v4Part = s.slice(lastColon + 1);
    const m = v4Part.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
    if (!m) return null;
    const octs = m.slice(1).map((x) => Number(x));
    if (octs.some((n) => n < 0 || n > 255)) return null;
    const hi = ((octs[0] << 8) | octs[1]).toString(16);
    const lo = ((octs[2] << 8) | octs[3]).toString(16);
    s = `${s.slice(0, lastColon + 1)}${hi}:${lo}`;
  }

  const dblParts = s.split("::");
  if (dblParts.length > 2) return null;

  const parseSide = (part) => {
    if (!part) return [];
    const tokens = part.split(":");
    const out = [];
    for (const tok of tokens) {
      if (!/^[0-9a-f]{1,4}$/.test(tok)) return null;
      out.push(parseInt(tok, 16));
    }
    return out;
  };

  if (dblParts.length === 1) {
    const groups = parseSide(dblParts[0]);
    return groups && groups.length === 8 ? groups : null;
  }

  const left = parseSide(dblParts[0]);
  const right = parseSide(dblParts[1]);
  if (!left || !right) return null;
  const missing = 8 - (left.length + right.length);
  if (missing < 1) return null;
  return [...left, ...new Array(missing).fill(0), ...right];
}

function checkIpLiteral(ipStr, allowLocalhost) {
  const host = String(ipStr || "").toLowerCase().replace(/^\[|\]$/g, "");
  if (host.includes(":")) {
    const g = parseIpv6Groups(host);
    if (!g) return `Invalid IPv6 address blocked: ${host}`;
    const allZero6 = g[0] === 0 && g[1] === 0 && g[2] === 0 && g[3] === 0 && g[4] === 0 && g[5] === 0;
    const allZero5 = g[0] === 0 && g[1] === 0 && g[2] === 0 && g[3] === 0 && g[4] === 0;
    if (allZero6 && g[6] === 0 && g[7] === 0) return "Unspecified IPv6 address (::) blocked";
    if (allZero6 && g[6] === 0 && g[7] === 1) {
      return allowLocalhost ? null : "Loopback IPv6 (::1) blocked (set allow_localhost=true to permit)";
    }
    if (allZero5 && g[5] === 0xffff) {
      const octets = [(g[6] >> 8) & 0xff, g[6] & 0xff, (g[7] >> 8) & 0xff, g[7] & 0xff];
      return checkIpv4Octets(octets, allowLocalhost, host);
    }
    if (g[0] === 0x0064 && g[1] === 0xff9b && ((g[2] === 0 && g[3] === 0 && g[4] === 0 && g[5] === 0) || g[2] === 0x0001)) {
      return `NAT64 IPv6 address blocked: ${host}`;
    }
    if ((g[0] & 0xffc0) === 0xfe80) return `Link-local IPv6 blocked: ${host}`;
    if ((g[0] & 0xfe00) === 0xfc00) return `Private ULA IPv6 blocked: ${host}`;
    if ((g[0] & 0xffc0) === 0xfec0) return `Site-local IPv6 blocked: ${host}`;
    if ((g[0] & 0xff00) === 0xff00) return `Multicast IPv6 blocked: ${host}`;
    if (g[0] === 0x2002) {
      const octets = [(g[1] >> 8) & 0xff, g[1] & 0xff, (g[2] >> 8) & 0xff, g[2] & 0xff];
      return checkIpv4Octets(octets, allowLocalhost, host);
    }
    return null;
  }
  const ipv4Match = host.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (ipv4Match) {
    return checkIpv4Octets(ipv4Match.slice(1).map(Number), allowLocalhost, host);
  }
  return null;
}

function isLoopbackHost(rawUrl) {
  try {
    const u = new URL(rawUrl);
    const h = (u.hostname || "").toLowerCase().replace(/^\[|\]$/g, "").replace(/\.+$/, "");
    return h === "localhost" || h.endsWith(".localhost") || h === "127.0.0.1" || h === "::1" || h.startsWith("127.");
  } catch {
    return false;
  }
}

function isBlockedHostnameOrIp(rawUrl, allowLocalhost) {
  let parsed;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return "Invalid URL";
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return `Disallowed URL scheme: ${parsed.protocol}`;
  }

  let host = (parsed.hostname || "").toLowerCase().replace(/^\[|\]$/g, "").replace(/\.+$/, "");
  if (!host) return "Missing hostname";

  const metadataHosts = new Set([
    "metadata.google.internal",
    "metadata.goog",
    "instance-data",
    "host.docker.internal",
    "ip6-localhost",
    "ip6-loopback",
    "169.254.169.254",
    "fd00:ec2::254",
  ]);
  if (metadataHosts.has(host)) return `Blocked internal/metadata host: ${host}`;
  if (
    host.endsWith(".internal") ||
    host.endsWith(".local") ||
    host.endsWith(".cluster.local")
  ) {
    return `Blocked internal domain: ${host}`;
  }

  if (host === "localhost" || host.endsWith(".localhost")) {
    return allowLocalhost ? null : "Loopback host blocked (set allow_localhost=true to permit)";
  }

  return checkIpLiteral(host, allowLocalhost);
}

const dnsPublicCache = new Map(); // `${host}|${allowLocalhost}` -> expiresAtMs
const DNS_CACHE_TTL_MS = 30000;

async function checkUrlWithDns(rawUrl, allowLocalhost) {
  const staticReason = isBlockedHostnameOrIp(rawUrl, allowLocalhost);
  if (staticReason) return staticReason;

  let parsed;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return "Invalid URL";
  }
  const host = (parsed.hostname || "").toLowerCase().replace(/^\[|\]$/g, "").replace(/\.+$/, "");
  if (!host) return "Missing hostname";
  if (host === "localhost" || host.endsWith(".localhost")) {
    return allowLocalhost ? null : "Loopback host blocked (set allow_localhost=true to permit)";
  }
  if (host.includes(":") || /^\d{1,3}(\.\d{1,3}){3}$/.test(host)) {
    return checkIpLiteral(host, allowLocalhost);
  }

  const cacheKey = `${host}|${allowLocalhost ? 1 : 0}`;
  const cachedUntil = dnsPublicCache.get(cacheKey);
  if (cachedUntil && cachedUntil > Date.now()) {
    return null;
  }

  let addrs;
  try {
    addrs = await dns.promises.lookup(host, { all: true, verbatim: true });
  } catch (err) {
    return `DNS resolution failed for ${host}: ${err && err.message ? err.message : err}`;
  }
  if (!Array.isArray(addrs) || addrs.length === 0) {
    return `DNS resolution returned no addresses for ${host}`;
  }
  for (const entry of addrs) {
    const ipReason = checkIpLiteral(entry.address, allowLocalhost);
    if (ipReason) {
      return `DNS resolved ${host} -> ${entry.address}: ${ipReason}`;
    }
  }
  if (dnsPublicCache.size > 512) {
    dnsPublicCache.clear();
  }
  dnsPublicCache.set(cacheKey, Date.now() + DNS_CACHE_TTL_MS);
  return null;
}

// ── Persistent Multi-Tab + Native CDP Browser State ─────────────────────────

let sharedSession = null;
const tabs = new Map(); // tabId -> { id, win, allowLocalhost, consoleLogs, networkErrors, lastBlocked }
let activeTabId = null;
let tabSeq = 0;

function ensureSession() {
  if (sharedSession) return sharedSession;
  const partition = IS_DAEMON
    ? "persist:modesty-browser"
    : `modesty-ephemeral-${Date.now()}-${Math.random().toString(16).slice(2)}`;
  sharedSession = session.fromPartition(partition, { cache: true });
  sharedSession.setUserAgent(USER_AGENT);
  sharedSession.setPermissionRequestHandler((_wc, _perm, callback) => callback(false));

  sharedSession.webRequest.onBeforeRequest((details, callback) => {
    const reqUrl = details.url || "";
    if (
      reqUrl.startsWith("about:") ||
      reqUrl.startsWith("data:") ||
      reqUrl.startsWith("blob:")
    ) {
      callback({ cancel: false });
      return;
    }
    // Check per-tab allowLocalhost flag based on webContentsId
    let allowLocal = false;
    let ownerTab = null;
    for (const t of tabs.values()) {
      if (!t.win.isDestroyed() && t.win.webContents.id === details.webContentsId) {
        allowLocal = Boolean(t.allowLocalhost);
        ownerTab = t;
        break;
      }
    }
    const staticReason = isBlockedHostnameOrIp(reqUrl, allowLocal);
    if (staticReason) {
      if (ownerTab) {
        ownerTab.lastBlocked = `${staticReason} (${reqUrl})`;
        ownerTab.networkErrors.push({
          ts: Date.now(),
          url: reqUrl,
          error: `SSRF blocked: ${staticReason}`,
        });
        if (ownerTab.networkErrors.length > MAX_NET_ERRORS) {
          ownerTab.networkErrors.shift();
        }
      }
      callback({ cancel: true });
      return;
    }
    checkUrlWithDns(reqUrl, allowLocal)
      .then((dnsReason) => {
        if (dnsReason) {
          if (ownerTab) {
            ownerTab.lastBlocked = `${dnsReason} (${reqUrl})`;
            ownerTab.networkErrors.push({
              ts: Date.now(),
              url: reqUrl,
              error: `SSRF blocked: ${dnsReason}`,
            });
            if (ownerTab.networkErrors.length > MAX_NET_ERRORS) {
              ownerTab.networkErrors.shift();
            }
          }
          callback({ cancel: true });
          return;
        }
        callback({ cancel: false });
      })
      .catch(() => callback({ cancel: true }));
  });

  sharedSession.webRequest.onCompleted((details) => {
    if (details.statusCode >= 400) {
      for (const t of tabs.values()) {
        if (!t.win.isDestroyed() && t.win.webContents.id === details.webContentsId) {
          t.networkErrors.push({
            ts: Date.now(),
            url: details.url,
            status: details.statusCode,
            method: details.method,
          });
          if (t.networkErrors.length > MAX_NET_ERRORS) t.networkErrors.shift();
          break;
        }
      }
    }
  });

  return sharedSession;
}

function attachCdp(win) {
  const dbg = win.webContents.debugger;
  if (!dbg.isAttached()) {
    dbg.attach("1.3");
  }
  return dbg;
}

async function createTab({ allowLocalhost = false, width = 1280, height = 800 } = {}) {
  if (tabs.size >= MAX_TABS) {
    // Evict oldest non-active tab if cap reached
    for (const [tid, t] of tabs.entries()) {
      if (tid !== activeTabId) {
        try {
          if (!t.win.isDestroyed()) t.win.destroy();
        } catch {
          // ignore
        }
        tabs.delete(tid);
        break;
      }
    }
  }

  const sess = ensureSession();
  const id = `t${++tabSeq}`;
  const win = new BrowserWindow({
    width: Math.max(320, Math.min(Number(width) || 1280, 2560)),
    height: Math.max(240, Math.min(Number(height) || 800, 2000)),
    show: false,
    webPreferences: {
      session: sess,
      offscreen: true,
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      javascript: true,
      images: true,
      backgroundThrottling: false,
    },
  });
  win.webContents.setFrameRate(30);

  const tab = {
    id,
    win,
    allowLocalhost: Boolean(allowLocalhost),
    consoleLogs: [],
    networkErrors: [],
    lastBlocked: null,
  };
  tabs.set(id, tab);
  activeTabId = id;

  const wc = win.webContents;
  attachCdp(win);

  wc.on("console-message", (_ev, level, message, line, sourceId) => {
    const levelNames = ["verbose", "info", "warn", "error"];
    tab.consoleLogs.push({
      ts: Date.now(),
      level: levelNames[level] || String(level),
      message: String(message || "").slice(0, 600),
      source: sourceId ? `${sourceId}:${line}` : "",
    });
    if (tab.consoleLogs.length > MAX_CONSOLE_LOGS) tab.consoleLogs.shift();
  });

  wc.on("will-navigate", (event, navUrl) => {
    if (tab.allowLocalhost && !isLoopbackHost(navUrl)) {
      tab.allowLocalhost = false;
    }
    const reason = isBlockedHostnameOrIp(navUrl, tab.allowLocalhost);
    if (reason) {
      tab.lastBlocked = `${reason} (${navUrl})`;
      event.preventDefault();
    }
  });

  wc.on("will-redirect", (event, navUrl) => {
    if (tab.allowLocalhost && !isLoopbackHost(navUrl)) {
      tab.allowLocalhost = false;
    }
    const reason = isBlockedHostnameOrIp(navUrl, tab.allowLocalhost);
    if (reason) {
      tab.lastBlocked = `${reason} (${navUrl})`;
      event.preventDefault();
    }
  });

  wc.setWindowOpenHandler(({ url }) => {
    const reason = isBlockedHostnameOrIp(url, tab.allowLocalhost);
    if (!reason && (url.startsWith("http://") || url.startsWith("https://"))) {
      // Open target=_blank links inside a new managed tab instead of an unmanaged popup
      createTab({ allowLocalhost: tab.allowLocalhost })
        .then((nt) => loadUrlWithTimeout(nt, url, NAV_TIMEOUT_MS).catch(() => {}))
        .catch(() => {});
    }
    return { action: "deny" };
  });

  win.on("closed", () => {
    tabs.delete(id);
    if (activeTabId === id) {
      const remaining = Array.from(tabs.keys());
      activeTabId = remaining.length ? remaining[remaining.length - 1] : null;
    }
  });

  return tab;
}

async function resolveTab(tabId, { createIfMissing = false, allowLocalhost = false } = {}) {
  const wanted = tabId || activeTabId;
  if (wanted && tabs.has(wanted)) {
    const t = tabs.get(wanted);
    if (!t.win.isDestroyed()) {
      if (allowLocalhost) t.allowLocalhost = true;
      return t;
    }
    tabs.delete(wanted);
  }
  if (createIfMissing) {
    return createTab({ allowLocalhost });
  }
  throw new Error(
    "No active browser tab. Call browser_open(url=...) first to open a page."
  );
}

function listTabsSummary() {
  const out = [];
  for (const [id, t] of tabs.entries()) {
    if (t.win.isDestroyed()) continue;
    const wc = t.win.webContents;
    out.push({
      tab_id: id,
      active: id === activeTabId,
      url: wc.getURL() || "about:blank",
      title: wc.getTitle() || "",
      can_go_back: wc.navigationHistory ? wc.navigationHistory.canGoBack() : wc.canGoBack(),
      can_go_forward: wc.navigationHistory ? wc.navigationHistory.canGoForward() : wc.canGoForward(),
    });
  }
  return out;
}

async function loadUrlWithTimeout(tab, targetUrl, timeoutMs = NAV_TIMEOUT_MS) {
  tab.lastBlocked = null;
  const win = tab.win;
  let timer = null;
  try {
    await Promise.race([
      win.loadURL(targetUrl, { userAgent: USER_AGENT }),
      new Promise((_, reject) => {
        timer = setTimeout(() => {
          try {
            if (!win.isDestroyed()) win.webContents.stop();
          } catch {
            // ignore
          }
          reject(new Error(`Navigation timed out after ${timeoutMs}ms: ${targetUrl}`));
        }, timeoutMs);
      }),
    ]);
  } catch (err) {
    // ERR_ABORTED (-3) frequently occurs on benign JS redirects or SPA history updates
    if (err && (err.code === "ERR_ABORTED" || err.errno === -3)) {
      if (tab.lastBlocked) {
        throw new Error(`Navigation blocked by SSRF guard: ${tab.lastBlocked}`);
      }
      await sleep(300);
      return;
    }
    throw err;
  } finally {
    if (timer) clearTimeout(timer);
  }
  if (tab.lastBlocked && (!win.webContents.getURL() || win.webContents.getURL() === "about:blank")) {
    throw new Error(`Navigation blocked by SSRF guard: ${tab.lastBlocked}`);
  }
}

// ── Interactive DOM Snapshot + @eN Element Ref Assignment ───────────────────

// Shared Shadow-DOM-aware helpers injected into page scripts
const SHADOW_DOM_HELPERS_JS = `
  function findDeep(root, css) {
    if (!root) return null;
    try {
      const hit = root.querySelector(css);
      if (hit) return hit;
    } catch {}
    for (const el of root.querySelectorAll("*")) {
      if (el.shadowRoot) {
        const hit = findDeep(el.shadowRoot, css);
        if (hit) return hit;
      }
    }
    return null;
  }
  function queryAllDeep(root, css, out) {
    if (!root) return out;
    try {
      for (const el of root.querySelectorAll(css)) out.push(el);
    } catch {}
    for (const el of root.querySelectorAll("*")) {
      if (el.shadowRoot) queryAllDeep(el.shadowRoot, css, out);
    }
    return out;
  }
`;

async function extractDomSnapshot(tab, { selector = "body", maxElements = 100 } = {}) {
  const selJson = JSON.stringify(selector || "body");
  const maxEl = Math.max(10, Math.min(Number(maxElements) || 100, 250));
  return tab.win.webContents.executeJavaScript(
    `(() => {
      const sel = ${selJson};
      const maxEl = ${maxEl};
      ${SHADOW_DOM_HELPERS_JS}

      // Clear stale refs across both light DOM and shadow roots
      for (const old of queryAllDeep(document, "[data-modesty-ref]", [])) {
        old.removeAttribute("data-modesty-ref");
      }

      const INTERACTIVE_TAGS = new Set(["A", "BUTTON", "INPUT", "TEXTAREA", "SELECT", "SUMMARY", "OPTION"]);
      const INTERACTIVE_ROLES = new Set([
        "button", "link", "textbox", "searchbox", "combobox", "checkbox",
        "radio", "switch", "tab", "menuitem", "option", "slider"
      ]);

      function isVisible(el) {
        if (!el || el.nodeType !== 1) return false;
        const st = window.getComputedStyle(el);
        if (!st || st.display === "none" || st.visibility === "hidden" || parseFloat(st.opacity) === 0) {
          return false;
        }
        const rect = el.getBoundingClientRect();
        if (rect.width < 2 || rect.height < 2) return false;
        return true;
      }

      function isInteractive(el) {
        if (INTERACTIVE_TAGS.has(el.tagName)) {
          if (el.tagName === "INPUT" && (el.type || "").toLowerCase() === "hidden") return false;
          if (el.tagName === "OPTION") return false;
          return true;
        }
        const role = (el.getAttribute("role") || "").toLowerCase();
        if (INTERACTIVE_ROLES.has(role)) return true;
        if (el.isContentEditable) return true;
        const ti = el.getAttribute("tabindex");
        if (ti !== null && ti !== "-1" && el.onclick) return true;
        return false;
      }

      function collectNodes(root, out) {
        if (!root) return;
        const children = root.children || [];
        for (const el of children) {
          if (out.length >= maxEl) return;
          if (isInteractive(el) && isVisible(el)) {
            out.push(el);
          }
          if (el.shadowRoot) collectNodes(el.shadowRoot, out);
          collectNodes(el, out);
        }
      }

      const foundEls = [];
      collectNodes(document.body || document.documentElement, foundEls);

      const elements = [];
      let idx = 0;
      for (const el of foundEls) {
        idx += 1;
        const ref = "e" + idx;
        el.setAttribute("data-modesty-ref", ref);
        const rect = el.getBoundingClientRect();
        const tag = el.tagName.toLowerCase();
        const role = (el.getAttribute("role") || "").toLowerCase();
        const type = tag === "input" ? (el.type || "text").toLowerCase() : "";
        const ariaLabel = (el.getAttribute("aria-label") || "").trim();
        const placeholder = (el.getAttribute("placeholder") || "").trim();
        const rawText = (el.innerText || el.textContent || "").replace(/\\s+/g, " ").trim();
        const label = (ariaLabel || rawText || placeholder || el.getAttribute("title") || el.getAttribute("name") || "").slice(0, 100);
        const item = {
          ref: "@" + ref,
          tag: type ? (tag + ":" + type) : (role ? (tag + "[" + role + "]") : tag),
          label,
          in_viewport: rect.bottom > 0 && rect.top < window.innerHeight && rect.right > 0 && rect.left < window.innerWidth,
          rect: {
            x: Math.round(rect.left),
            y: Math.round(rect.top),
            w: Math.round(rect.width),
            h: Math.round(rect.height),
          },
        };
        if (tag === "a" && el.href) item.href = el.href.slice(0, 220);
        if (tag === "input" || tag === "textarea") {
          if (type === "password") {
            item.value = el.value ? "***" : "";
          } else if (type === "checkbox" || type === "radio") {
            item.checked = Boolean(el.checked);
          } else if (el.value) {
            item.value = String(el.value).slice(0, 120);
          }
          if (placeholder) item.placeholder = placeholder.slice(0, 80);
        }
        if (tag === "select") {
          item.value = el.value;
          item.options = Array.from(el.options).slice(0, 20).map((o) => ({
            value: o.value,
            label: (o.textContent || "").trim().slice(0, 60),
            selected: o.selected,
          }));
        }
        if (el.disabled) item.disabled = true;
        elements.push(item);
      }

      // Detect CAPTCHA / anti-bot challenge gates cleanly (never bypass!)
      const bodyTextSample = ((document.body && document.body.innerText) || "").slice(0, 4000).toLowerCase();
      const titleLower = (document.title || "").toLowerCase();
      const hasCaptchaIframe = Boolean(
        document.querySelector(
          'iframe[src*="recaptcha"], iframe[src*="hcaptcha"], iframe[src*="challenges.cloudflare.com"], .cf-turnstile, #cf-challenge-running'
        )
      );
      const captchaDetected =
        hasCaptchaIframe ||
        titleLower.includes("just a moment") ||
        titleLower.includes("attention required") ||
        bodyTextSample.includes("verify you are human") ||
        bodyTextSample.includes("checking your browser before accessing");

      // Resolve extraction target (supports @eN or CSS selector, including inside Shadow DOM)
      let target = null;
      if (sel === "body") {
        target = document.body || document.documentElement;
      } else if (sel.startsWith("@e")) {
        target = findDeep(document, '[data-modesty-ref="' + sel.slice(1) + '"]');
      } else {
        target = findDeep(document, sel);
      }

      const seenLinks = new Set();
      const links = [];
      for (const a of Array.from(document.querySelectorAll("a[href]"))) {
        const href = a.href || "";
        if (!href.startsWith("http://") && !href.startsWith("https://")) continue;
        if (seenLinks.has(href)) continue;
        seenLinks.add(href);
        const text = (a.innerText || a.textContent || "").replace(/\\s+/g, " ").trim().slice(0, 140);
        links.push({ text: text || href, href });
        if (links.length >= 15) break;
      }

      const docEl = document.documentElement;
      return {
        found: Boolean(target),
        title: document.title || "",
        url: location.href,
        scroll: {
          x: Math.round(window.scrollX || 0),
          y: Math.round(window.scrollY || 0),
          viewport_w: window.innerWidth,
          viewport_h: window.innerHeight,
          scroll_h: Math.max(docEl ? docEl.scrollHeight : 0, document.body ? document.body.scrollHeight : 0),
        },
        captcha_detected: captchaDetected,
        elements,
        html: target ? (target.outerHTML || "") : "",
        text: target ? ((target.innerText || target.textContent || "").trim()) : "",
        links_top_15: links,
      };
    })()`,
    true
  );
}

// ── Element Locator + Real CDP Input Actions ────────────────────────────────

async function locateAndScrollElement(tab, refOrSelector) {
  const queryJson = JSON.stringify(String(refOrSelector || "").trim());
  return tab.win.webContents.executeJavaScript(
    `(() => {
      const q = ${queryJson};
      if (!q) return { ok: false, error: "Empty ref_or_selector" };

      function findDeep(root, css) {
        let hit = root.querySelector(css);
        if (hit) return hit;
        for (const el of root.querySelectorAll("*")) {
          if (el.shadowRoot) {
            hit = findDeep(el.shadowRoot, css);
            if (hit) return hit;
          }
        }
        return null;
      }

      const css = q.startsWith("@e") ? ('[data-modesty-ref="' + q.slice(1) + '"]') : q;
      const el = findDeep(document, css);
      if (!el) return { ok: false, error: "Element not found: " + q };

      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
      const rect = el.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) {
        return { ok: false, error: "Element is hidden / zero-size: " + q };
      }
      return {
        ok: true,
        tag: el.tagName.toLowerCase(),
        type: (el.type || "").toLowerCase(),
        x: rect.left + rect.width / 2,
        y: rect.top + rect.height / 2,
        text: (el.innerText || el.textContent || el.getAttribute("aria-label") || "").trim().slice(0, 80),
      };
    })()`,
    true
  );
}

async function cdpClickPoint(tab, x, y, doubleClick = false) {
  const dbg = attachCdp(tab.win);
  const cx = Math.max(1, Math.round(x));
  const cy = Math.max(1, Math.round(y));
  await dbg.sendCommand("Input.dispatchMouseEvent", { type: "mouseMoved", x: cx, y: cy });
  await dbg.sendCommand("Input.dispatchMouseEvent", {
    type: "mousePressed",
    x: cx,
    y: cy,
    button: "left",
    clickCount: 1,
  });
  await dbg.sendCommand("Input.dispatchMouseEvent", {
    type: "mouseReleased",
    x: cx,
    y: cy,
    button: "left",
    clickCount: 1,
  });
  if (doubleClick) {
    await dbg.sendCommand("Input.dispatchMouseEvent", {
      type: "mousePressed",
      x: cx,
      y: cy,
      button: "left",
      clickCount: 2,
    });
    await dbg.sendCommand("Input.dispatchMouseEvent", {
      type: "mouseReleased",
      x: cx,
      y: cy,
      button: "left",
      clickCount: 2,
    });
  }
}

const KEY_MAP = {
  Enter: { key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, text: "\r" },
  Tab: { key: "Tab", code: "Tab", windowsVirtualKeyCode: 9 },
  Escape: { key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 },
  Backspace: { key: "Backspace", code: "Backspace", windowsVirtualKeyCode: 8 },
  Delete: { key: "Delete", code: "Delete", windowsVirtualKeyCode: 46 },
  Space: { key: " ", code: "Space", windowsVirtualKeyCode: 32, text: " " },
  ArrowUp: { key: "ArrowUp", code: "ArrowUp", windowsVirtualKeyCode: 38 },
  ArrowDown: { key: "ArrowDown", code: "ArrowDown", windowsVirtualKeyCode: 40 },
  ArrowLeft: { key: "ArrowLeft", code: "ArrowLeft", windowsVirtualKeyCode: 37 },
  ArrowRight: { key: "ArrowRight", code: "ArrowRight", windowsVirtualKeyCode: 39 },
  PageUp: { key: "PageUp", code: "PageUp", windowsVirtualKeyCode: 33 },
  PageDown: { key: "PageDown", code: "PageDown", windowsVirtualKeyCode: 34 },
  Home: { key: "Home", code: "Home", windowsVirtualKeyCode: 36 },
  End: { key: "End", code: "End", windowsVirtualKeyCode: 35 },
};

async function cdpPressKey(tab, keyName, modifiers = []) {
  const dbg = attachCdp(tab.win);
  let modBits = 0;
  for (const m of modifiers || []) {
    const ml = String(m).toLowerCase();
    if (ml === "alt") modBits |= 1;
    if (ml === "ctrl" || ml === "control") modBits |= 2;
    if (ml === "meta" || ml === "cmd" || ml === "command") modBits |= 4;
    if (ml === "shift") modBits |= 8;
  }
  const spec = KEY_MAP[keyName] || {
    key: String(keyName),
    code: String(keyName).length === 1 ? `Key${String(keyName).toUpperCase()}` : String(keyName),
    windowsVirtualKeyCode: String(keyName).length === 1 ? String(keyName).toUpperCase().charCodeAt(0) : 0,
    text: String(keyName).length === 1 && modBits === 0 ? String(keyName) : undefined,
  };
  await dbg.sendCommand("Input.dispatchKeyEvent", {
    type: spec.text ? "keyDown" : "rawKeyDown",
    modifiers: modBits,
    key: spec.key,
    code: spec.code,
    windowsVirtualKeyCode: spec.windowsVirtualKeyCode,
    text: spec.text,
    unmodifiedText: spec.text,
  });
  await dbg.sendCommand("Input.dispatchKeyEvent", {
    type: "keyUp",
    modifiers: modBits,
    key: spec.key,
    code: spec.code,
    windowsVirtualKeyCode: spec.windowsVirtualKeyCode,
  });
}

async function setRefOverlays(tab, visible) {
  await tab.win.webContents.executeJavaScript(
    `(() => {
      const existing = document.getElementById("__modesty_som_overlay__");
      if (existing) existing.remove();
      if (!${Boolean(visible)}) return;
      const box = document.createElement("div");
      box.id = "__modesty_som_overlay__";
      box.style.cssText = "position:fixed;inset:0;pointer-events:none;z-index:2147483647;";
      ${SHADOW_DOM_HELPERS_JS}
      for (const el of queryAllDeep(document, "[data-modesty-ref]", [])) {
        const ref = el.getAttribute("data-modesty-ref");
        const r = el.getBoundingClientRect();
        if (r.width < 2 || r.height < 2 || r.bottom < 0 || r.top > window.innerHeight) continue;
        const outline = document.createElement("div");
        outline.style.cssText =
          "position:fixed;left:" + r.left + "px;top:" + r.top + "px;width:" + r.width + "px;height:" + r.height +
          "px;border:1.5px solid #ff6556;background:rgba(255,101,86,0.08);box-sizing:border-box;";
        const badge = document.createElement("span");
        badge.textContent = "@" + ref;
        badge.style.cssText =
          "position:absolute;top:-1px;left:-1px;background:#ff6556;color:#fff;font:700 10px/1.1 monospace;padding:1px 3px;border-radius:2px;";
        outline.appendChild(badge);
        box.appendChild(outline);
      }
      document.documentElement.appendChild(box);
    })()`,
    true
  );
}

// ── Command Dispatcher ──────────────────────────────────────────────────────

async function handleAction(spec) {
  const action = String(spec.action || "open");
  const allowLocalhost = Boolean(spec.allow_localhost);
  const waitMs = Math.max(0, Math.min(Number(spec.wait_ms ?? 900), 15000));

  if (action === "ping") {
    return { ok: true, pong: true, tabs: listTabsSummary() };
  }

  if (action === "tabs") {
    const sub = String(spec.sub_action || "list");
    if (sub === "list") {
      return { ok: true, active_tab: activeTabId, tabs: listTabsSummary() };
    }
    if (sub === "new") {
      const tab = await createTab({ allowLocalhost });
      if (spec.url) {
        const blocked = isBlockedHostnameOrIp(spec.url, allowLocalhost);
        if (blocked) throw new Error(blocked);
        await loadUrlWithTimeout(tab, spec.url, NAV_TIMEOUT_MS);
        await sleep(waitMs);
      }
      const snap = await extractDomSnapshot(tab, { maxElements: 100 });
      return { ok: true, tab_id: tab.id, active_tab: activeTabId, tabs: listTabsSummary(), ...snap };
    }
    if (sub === "switch") {
      const tid = String(spec.tab_id || "");
      if (!tabs.has(tid)) throw new Error(`Tab not found: ${tid}`);
      activeTabId = tid;
      const tab = tabs.get(tid);
      const snap = await extractDomSnapshot(tab, { maxElements: 100 });
      return { ok: true, tab_id: tid, active_tab: activeTabId, tabs: listTabsSummary(), ...snap };
    }
    if (sub === "close") {
      const tid = String(spec.tab_id || activeTabId || "");
      if (!tid || !tabs.has(tid)) throw new Error(`Tab not found: ${tid}`);
      const tab = tabs.get(tid);
      tabs.delete(tid);
      if (!tab.win.isDestroyed()) tab.win.destroy();
      if (activeTabId === tid) {
        const rem = Array.from(tabs.keys());
        activeTabId = rem.length ? rem[rem.length - 1] : null;
      }
      return { ok: true, closed_tab: tid, active_tab: activeTabId, tabs: listTabsSummary() };
    }
    throw new Error(`Unknown tabs sub_action: ${sub}`);
  }

  if (action === "open") {
    const url = String(spec.url || "");
    const blocked = isBlockedHostnameOrIp(url, allowLocalhost);
    if (blocked) throw new Error(blocked);
    const tab = spec.new_tab
      ? await createTab({ allowLocalhost })
      : await resolveTab(spec.tab_id, { createIfMissing: true, allowLocalhost });
    tab.allowLocalhost = Boolean(allowLocalhost);
    activeTabId = tab.id;
    await loadUrlWithTimeout(tab, url, NAV_TIMEOUT_MS);
    await sleep(waitMs);
    const snap = await extractDomSnapshot(tab, {
      selector: spec.selector || "body",
      maxElements: spec.max_elements || 100,
    });
    return { ok: true, tab_id: tab.id, tabs: listTabsSummary(), ...snap };
  }

  if (action === "snapshot" || action === "extract") {
    let tab;
    if (spec.url) {
      const blocked = isBlockedHostnameOrIp(spec.url, allowLocalhost);
      if (blocked) throw new Error(blocked);
      tab = await resolveTab(spec.tab_id, { createIfMissing: true, allowLocalhost });
      tab.allowLocalhost = Boolean(allowLocalhost);
      activeTabId = tab.id;
      await loadUrlWithTimeout(tab, spec.url, NAV_TIMEOUT_MS);
      await sleep(waitMs);
    } else {
      tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    }
    const snap = await extractDomSnapshot(tab, {
      selector: spec.selector || "body",
      maxElements: spec.max_elements || 100,
    });
    return {
      ok: true,
      tab_id: tab.id,
      tabs: listTabsSummary(),
      console_error_count: tab.consoleLogs.filter((l) => l.level === "error").length,
      network_error_count: tab.networkErrors.length,
      ...snap,
    };
  }

  if (action === "click") {
    let tab;
    if (spec.url) {
      const blocked = isBlockedHostnameOrIp(spec.url, allowLocalhost);
      if (blocked) throw new Error(blocked);
      tab = await resolveTab(spec.tab_id, { createIfMissing: true, allowLocalhost });
      tab.allowLocalhost = Boolean(allowLocalhost);
      activeTabId = tab.id;
      await loadUrlWithTimeout(tab, spec.url, NAV_TIMEOUT_MS);
      await sleep(Math.min(waitMs, 600));
    } else {
      tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    }
    const target = spec.ref_or_selector || spec.selector;
    const loc = await locateAndScrollElement(tab, target);
    if (!loc || !loc.ok) throw new Error((loc && loc.error) || `Element not found: ${target}`);
    await cdpClickPoint(tab, loc.x, loc.y, Boolean(spec.double_click));
    await sleep(waitMs);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return { ok: true, tab_id: tab.id, clicked: target, clicked_text: loc.text, tabs: listTabsSummary(), ...snap };
  }

  if (action === "type") {
    let tab;
    if (spec.url) {
      const blocked = isBlockedHostnameOrIp(spec.url, allowLocalhost);
      if (blocked) throw new Error(blocked);
      tab = await resolveTab(spec.tab_id, { createIfMissing: true, allowLocalhost });
      tab.allowLocalhost = Boolean(allowLocalhost);
      activeTabId = tab.id;
      await loadUrlWithTimeout(tab, spec.url, NAV_TIMEOUT_MS);
      await sleep(Math.min(waitMs, 600));
    } else {
      tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    }
    const target = spec.ref_or_selector || spec.selector;
    const loc = await locateAndScrollElement(tab, target);
    if (!loc || !loc.ok) throw new Error((loc && loc.error) || `Element not found: ${target}`);
    await cdpClickPoint(tab, loc.x, loc.y, false);
    if (spec.clear !== false) {
      const qJson = JSON.stringify(String(target));
      await tab.win.webContents.executeJavaScript(
        `(() => {
          ${SHADOW_DOM_HELPERS_JS}
          const q = ${qJson};
          const css = q.startsWith("@e") ? ('[data-modesty-ref="' + q.slice(1) + '"]') : q;
          const el = findDeep(document, css);
          if (el) {
            el.focus();
            if ("value" in el) {
              const proto = el.tagName === "TEXTAREA" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
              const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
              if (setter) setter.call(el, "");
              else el.value = "";
              el.dispatchEvent(new Event("input", { bubbles: true }));
            } else if (el.isContentEditable) {
              el.textContent = "";
            }
          }
        })()`,
        true
      );
    }
    const dbg = attachCdp(tab.win);
    await dbg.sendCommand("Input.insertText", { text: String(spec.text ?? "") });
    if (spec.submit) {
      await cdpPressKey(tab, "Enter", []);
    }
    await sleep(waitMs);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return { ok: true, tab_id: tab.id, typed_into: target, submitted: Boolean(spec.submit), tabs: listTabsSummary(), ...snap };
  }

  if (action === "press") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    await cdpPressKey(tab, String(spec.key || "Enter"), spec.modifiers || []);
    await sleep(waitMs);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return { ok: true, tab_id: tab.id, pressed: spec.key, tabs: listTabsSummary(), ...snap };
  }

  if (action === "select") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const target = spec.ref_or_selector || spec.selector;
    const qJson = JSON.stringify(String(target || ""));
    const valJson = JSON.stringify(String(spec.value ?? ""));
    const res = await tab.win.webContents.executeJavaScript(
      `(() => {
        ${SHADOW_DOM_HELPERS_JS}
        const q = ${qJson};
        const wanted = ${valJson};
        const css = q.startsWith("@e") ? ('[data-modesty-ref="' + q.slice(1) + '"]') : q;
        const el = findDeep(document, css);
        if (!el || el.tagName !== "SELECT") return { ok: false, error: "Select element not found: " + q };
        let matched = null;
        for (const opt of Array.from(el.options)) {
          if (opt.value === wanted || (opt.textContent || "").trim() === wanted) {
            matched = opt.value;
            break;
          }
        }
        if (matched === null) return { ok: false, error: "Option not found in select: " + wanted };
        el.value = matched;
        el.dispatchEvent(new Event("input", { bubbles: true }));
        el.dispatchEvent(new Event("change", { bubbles: true }));
        return { ok: true, selected: matched };
      })()`,
      true
    );
    if (!res || !res.ok) throw new Error((res && res.error) || "Select failed");
    await sleep(waitMs);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return { ok: true, tab_id: tab.id, selected: res.selected, tabs: listTabsSummary(), ...snap };
  }

  if (action === "scroll") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const dir = String(spec.direction || "down").toLowerCase();
    const amt = Math.max(50, Math.min(Number(spec.amount) || 650, 5000));
    const targetJson = JSON.stringify(String(spec.ref_or_selector || ""));
    await tab.win.webContents.executeJavaScript(
      `(() => {
        ${SHADOW_DOM_HELPERS_JS}
        const q = ${targetJson};
        const dir = ${JSON.stringify(dir)};
        const amt = ${amt};
        let scroller = null;
        if (q) {
          const css = q.startsWith("@e") ? ('[data-modesty-ref="' + q.slice(1) + '"]') : q;
          scroller = findDeep(document, css);
        }
        if (scroller) {
          if (dir === "top") scroller.scrollTop = 0;
          else if (dir === "bottom") scroller.scrollTop = scroller.scrollHeight;
          else if (dir === "up") scroller.scrollTop -= amt;
          else scroller.scrollTop += amt;
        } else {
          if (dir === "top") window.scrollTo(0, 0);
          else if (dir === "bottom") window.scrollTo(0, document.documentElement.scrollHeight);
          else if (dir === "up") window.scrollBy(0, -amt);
          else window.scrollBy(0, amt);
        }
      })()`,
      true
    );
    await sleep(waitMs);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return { ok: true, tab_id: tab.id, direction: dir, tabs: listTabsSummary(), ...snap };
  }

  if (action === "wait") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const timeout = Math.max(200, Math.min(Number(spec.timeout_ms) || 10000, 25000));
    const sel = spec.selector ? String(spec.selector) : null;
    const text = spec.text ? String(spec.text) : null;
    const deadline = Date.now() + timeout;
    let matched = false;
    while (Date.now() < deadline) {
      matched = await tab.win.webContents.executeJavaScript(
        `(() => {
          ${SHADOW_DOM_HELPERS_JS}
          const sel = ${JSON.stringify(sel)};
          const txt = ${JSON.stringify(text)};
          let ok = true;
          if (sel) {
            const css = sel.startsWith("@e") ? ('[data-modesty-ref="' + sel.slice(1) + '"]') : sel;
            ok = ok && Boolean(findDeep(document, css));
          }
          if (txt) {
            const body = (document.body && (document.body.innerText || document.body.textContent)) || "";
            ok = ok && body.toLowerCase().includes(txt.toLowerCase());
          }
          return ok;
        })()`,
        true
      );
      if (matched) break;
      await sleep(200);
    }
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return { ok: matched, matched, tab_id: tab.id, tabs: listTabsSummary(), ...snap };
  }

  if (action === "navigate") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const nav = String(spec.nav_action || "reload");
    const wc = tab.win.webContents;
    if (nav === "back") {
      if (wc.navigationHistory ? wc.navigationHistory.canGoBack() : wc.canGoBack()) {
        wc.navigationHistory ? wc.navigationHistory.goBack() : wc.goBack();
      }
    } else if (nav === "forward") {
      if (wc.navigationHistory ? wc.navigationHistory.canGoForward() : wc.canGoForward()) {
        wc.navigationHistory ? wc.navigationHistory.goForward() : wc.goForward();
      }
    } else if (nav === "reload") {
      wc.reload();
    } else {
      throw new Error(`Unknown navigate action: ${nav}`);
    }
    await sleep(waitMs);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return { ok: true, tab_id: tab.id, nav_action: nav, tabs: listTabsSummary(), ...snap };
  }

  if (action === "screenshot") {
    let tab;
    if (spec.url) {
      const blocked = isBlockedHostnameOrIp(spec.url, allowLocalhost);
      if (blocked) throw new Error(blocked);
      tab = await resolveTab(spec.tab_id, { createIfMissing: true, allowLocalhost });
      tab.allowLocalhost = Boolean(allowLocalhost);
      activeTabId = tab.id;
      await loadUrlWithTimeout(tab, spec.url, NAV_TIMEOUT_MS);
      await sleep(waitMs);
    } else {
      tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    }
    const width = Math.max(320, Math.min(Number(spec.width) || 1280, 2560));
    const height = Math.max(240, Math.min(Number(spec.height) || 800, 2000));
    tab.win.setContentSize(width, height);
    await sleep(150);

    let elements = [];
    if (spec.annotate_refs) {
      const snap = await extractDomSnapshot(tab, { maxElements: 100 });
      elements = snap.elements || [];
      await setRefOverlays(tab, true);
      await sleep(80);
    }

    const dbg = attachCdp(tab.win);
    let pngBuf;
    try {
      if (spec.full_page) {
        const shot = await Promise.race([
          dbg.sendCommand("Page.captureScreenshot", {
            format: "png",
            captureBeyondViewport: true,
            fromSurface: true,
          }),
          sleep(8000).then(() => {
            throw new Error("CDP full_page screenshot timed out");
          }),
        ]);
        pngBuf = Buffer.from(shot.data, "base64");
      } else {
        const img = await tab.win.webContents.capturePage();
        pngBuf = img.toPNG();
      }
    } finally {
      if (spec.annotate_refs) {
        await setRefOverlays(tab, false).catch(() => {});
      }
    }
    const outPath = String(spec.output_path || "");
    if (!outPath) throw new Error("screenshot action requires output_path");
    fs.mkdirSync(path.dirname(outPath), { recursive: true });
    fs.writeFileSync(outPath, pngBuf);
    return {
      ok: true,
      tab_id: tab.id,
      path: outPath,
      title: tab.win.webContents.getTitle() || "",
      url: tab.win.webContents.getURL() || "",
      full_page: Boolean(spec.full_page),
      annotated: Boolean(spec.annotate_refs),
      elements: spec.annotate_refs ? elements : undefined,
      tabs: listTabsSummary(),
    };
  }

  if (action === "eval") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const expr = String(spec.expression || "");
    if (!expr.trim()) throw new Error("eval requires a non-empty expression");
    const dbg = attachCdp(tab.win);
    const evaluated = await dbg.sendCommand("Runtime.evaluate", {
      expression: expr,
      returnByValue: true,
      awaitPromise: true,
    });
    if (evaluated.exceptionDetails) {
      const msg =
        (evaluated.exceptionDetails.exception && evaluated.exceptionDetails.exception.description) ||
        evaluated.exceptionDetails.text ||
        "JavaScript evaluation error";
      throw new Error(msg);
    }
    return {
      ok: true,
      tab_id: tab.id,
      url: tab.win.webContents.getURL() || "",
      result: evaluated.result ? evaluated.result.value : null,
    };
  }

  if (action === "cookies") {
    const sess = ensureSession();
    const sub = String(spec.sub_action || "list");
    if (sub === "list") {
      const filter = spec.domain ? { domain: String(spec.domain) } : {};
      const cookies = await sess.cookies.get(filter);
      return {
        ok: true,
        count: cookies.length,
        cookies: cookies.slice(0, 100).map((c) => ({
          name: c.name,
          domain: c.domain,
          path: c.path,
          secure: Boolean(c.secure),
          httpOnly: Boolean(c.httpOnly),
          session: Boolean(c.session),
          expirationDate: c.expirationDate || null,
          value_len: (c.value || "").length,
        })),
      };
    }
    if (sub === "clear") {
      if (spec.domain) {
        const cookies = await sess.cookies.get({ domain: String(spec.domain) });
        for (const c of cookies) {
          const proto = c.secure ? "https" : "http";
          const dom = (c.domain || "").replace(/^\./, "");
          if (dom) {
            await sess.cookies.remove(`${proto}://${dom}${c.path || "/"}`, c.name).catch(() => {});
          }
        }
        return { ok: true, cleared_domain: spec.domain, removed: cookies.length };
      }
      await sess.clearStorageData({
        storages: ["cookies", "localstorage", "sessionstorage", "indexdb", "cachestorage"],
      });
      return { ok: true, cleared: "all_storage_and_cookies" };
    }
    throw new Error(`Unknown cookies sub_action: ${sub}`);
  }

  if (action === "console") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const logs = tab.consoleLogs.slice();
    const netErrors = tab.networkErrors.slice();
    if (spec.clear) {
      tab.consoleLogs.length = 0;
      tab.networkErrors.length = 0;
    }
    return {
      ok: true,
      tab_id: tab.id,
      url: tab.win.webContents.getURL() || "",
      console_logs: logs,
      network_errors: netErrors,
    };
  }

  throw new Error(`Unknown browser action: ${action}`);
}

// ── Entrypoints: Persistent Daemon vs Single-Shot ───────────────────────────

async function runDaemon() {
  ensureSession();
  emitDaemon(0, { ok: true, ready: true, profile_dir: PROFILE_DIR });

  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  let chain = Promise.resolve();

  rl.on("line", (line) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    let req;
    try {
      req = JSON.parse(trimmed);
    } catch (err) {
      emitDaemon(null, { ok: false, error: `Invalid request JSON: ${err.message}` });
      return;
    }
    const reqId = req.id ?? null;
    if (req.action === "shutdown") {
      emitDaemon(reqId, { ok: true, shutting_down: true });
      app.exit(0);
      return;
    }
    chain = chain.then(async () => {
      try {
        const res = await handleAction(req);
        emitDaemon(reqId, res);
      } catch (err) {
        emitDaemon(reqId, {
          ok: false,
          error: err && err.message ? err.message : String(err),
        });
      }
    });
  });

  rl.on("close", () => {
    app.exit(0);
  });
}

function readSingleSpecFromStdin(timeoutMs = STDIN_TIMEOUT_MS) {
  return new Promise((resolve, reject) => {
    let data = "";
    let settled = false;
    const finish = (err, val) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (err) reject(err);
      else resolve(val);
    };
    const timer = setTimeout(() => finish(new Error("Timed out reading task JSON from stdin")), timeoutMs);
    process.stdin.setEncoding("utf8");
    process.stdin.on("data", (c) => (data += c));
    process.stdin.on("end", () => finish(null, data.trim()));
    process.stdin.on("error", (e) => finish(e));
    process.stdin.resume();
  });
}

async function runSingleShot() {
  try {
    const raw = await readSingleSpecFromStdin();
    const spec = JSON.parse(raw);
    const res = await handleAction(spec);
    emitSingle(res);
    app.exit(res.ok ? 0 : 1);
  } catch (err) {
    emitSingle({ ok: false, error: err && err.message ? err.message : String(err) });
    app.exit(1);
  }
}

app.on("window-all-closed", (e) => {
  if (IS_DAEMON) {
    e.preventDefault();
  }
});

app.whenReady().then(IS_DAEMON ? runDaemon : runSingleShot);
