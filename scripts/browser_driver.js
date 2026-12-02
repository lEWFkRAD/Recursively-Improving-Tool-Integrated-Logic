"use strict";

/**
 * Headless Electron driver for Modesty Browser MCP.
 *
 * Reads a JSON task specification from stdin, opens a sandboxed offscreen
 * BrowserWindow with an ephemeral non-persistent memory session partition
 * (contextIsolation: true, nodeIntegration: false, sandbox: true), performs
 * the requested action with an explicit navigation timeout, and prints a
 * single result line prefixed with __MODESTY_BROWSER_RESULT__:
 */

const fs = require("fs");
const path = require("path");
const { app, BrowserWindow, session } = require("electron");

const RESULT_PREFIX = "__MODESTY_BROWSER_RESULT__:";
const NAV_TIMEOUT_MS = 20000;
const STDIN_TIMEOUT_MS = 5000;

app.disableHardwareAcceleration();
app.commandLine.appendSwitch("disable-gpu");
app.commandLine.appendSwitch("disable-dev-shm-usage");
app.commandLine.appendSwitch("mute-audio");

function emitResult(obj) {
  process.stdout.write(`${RESULT_PREFIX}${JSON.stringify(obj)}\n`);
}

function sleep(ms) {
  const clamped = Math.max(0, Math.min(Number(ms) || 0, 15000));
  return new Promise((resolve) => setTimeout(resolve, clamped));
}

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
  // Strip zone index if present (e.g. fe80::1%eth0)
  const pct = s.indexOf("%");
  if (pct !== -1) s = s.slice(0, pct);

  // Convert embedded dotted-quad IPv4 suffix (e.g. ::ffff:127.0.0.1) to two hex groups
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

  let host = (parsed.hostname || "").toLowerCase().replace(/^\[|\]$/g, "");
  if (!host) {
    return "Missing hostname";
  }

  const metadataHosts = new Set([
    "metadata.google.internal",
    "metadata.goog",
    "instance-data",
    "169.254.169.254",
    "fd00:ec2::254",
  ]);
  if (metadataHosts.has(host)) {
    return `Blocked metadata host: ${host}`;
  }

  if (host === "localhost" || host.endsWith(".localhost")) {
    return allowLocalhost ? null : "Loopback host blocked (set allow_localhost=true to permit)";
  }

  // IPv6 literal check (decodes ::ffff:XXXX:XXXX, ::ffff:a.b.c.d, fe80::/10, 64:ff9b::/96, etc.)
  if (host.includes(":")) {
    const g = parseIpv6Groups(host);
    if (!g) {
      return `Invalid IPv6 address blocked: ${host}`;
    }
    const allZeroPrefix6 = g[0] === 0 && g[1] === 0 && g[2] === 0 && g[3] === 0 && g[4] === 0 && g[5] === 0;
    const allZeroPrefix5 = g[0] === 0 && g[1] === 0 && g[2] === 0 && g[3] === 0 && g[4] === 0;

    if (allZeroPrefix6 && g[6] === 0 && g[7] === 0) {
      return "Unspecified IPv6 address (::) blocked";
    }
    if (allZeroPrefix6 && g[6] === 0 && g[7] === 1) {
      return allowLocalhost ? null : "Loopback IPv6 (::1) blocked (set allow_localhost=true to permit)";
    }
    // IPv4-mapped IPv6 (::ffff:0:0/96) — handles both hex ::ffff:7f00:1 and dotted ::ffff:127.0.0.1
    if (allZeroPrefix5 && g[5] === 0xffff) {
      const octets = [(g[6] >> 8) & 0xff, g[6] & 0xff, (g[7] >> 8) & 0xff, g[7] & 0xff];
      return checkIpv4Octets(octets, allowLocalhost, host);
    }
    // NAT64 well-known prefix (64:ff9b::/96) & local-use NAT64 (64:ff9b:1::/48)
    if (g[0] === 0x0064 && g[1] === 0xff9b && ((g[2] === 0 && g[3] === 0 && g[4] === 0 && g[5] === 0) || g[2] === 0x0001)) {
      return `NAT64 IPv6 address (64:ff9b::/96) blocked: ${host}`;
    }
    // Link-local IPv6 (fe80::/10 => 0xfe80..0xfebf)
    if ((g[0] & 0xffc0) === 0xfe80) {
      return `Link-local IPv6 (fe80::/10) blocked: ${host}`;
    }
    // Unique local / private IPv6 (fc00::/7)
    if ((g[0] & 0xfe00) === 0xfc00) {
      return `Private ULA IPv6 (fc00::/7) blocked: ${host}`;
    }
    // Deprecated site-local IPv6 (fec0::/10)
    if ((g[0] & 0xffc0) === 0xfec0) {
      return `Site-local IPv6 (fec0::/10) blocked: ${host}`;
    }
    // Multicast IPv6 (ff00::/8)
    if ((g[0] & 0xff00) === 0xff00) {
      return `Multicast IPv6 (ff00::/8) blocked: ${host}`;
    }
    // 6to4 IPv6 (2002::/16) — inspect embedded IPv4
    if (g[0] === 0x2002) {
      const octets = [(g[1] >> 8) & 0xff, g[1] & 0xff, (g[2] >> 8) & 0xff, g[2] & 0xff];
      return checkIpv4Octets(octets, allowLocalhost, host);
    }
    return null;
  }

  const ipv4Match = host.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (ipv4Match) {
    const octets = ipv4Match.slice(1).map((x) => Number(x));
    return checkIpv4Octets(octets, allowLocalhost, host);
  }

  return null;
}

function readTaskSpecFromStdin(timeoutMs = STDIN_TIMEOUT_MS) {
  return new Promise((resolve, reject) => {
    let data = "";
    let settled = false;
    const finish = (err, value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      process.stdin.removeAllListeners("data");
      process.stdin.removeAllListeners("end");
      process.stdin.removeAllListeners("error");
      if (err) reject(err);
      else resolve(value);
    };
    const timer = setTimeout(() => {
      finish(new Error("Timed out reading task JSON from stdin"));
    }, timeoutMs);

    process.stdin.setEncoding("utf8");
    process.stdin.on("data", (chunk) => {
      data += chunk;
    });
    process.stdin.on("end", () => {
      finish(null, data.trim());
    });
    process.stdin.on("error", (err) => {
      finish(err);
    });
    process.stdin.resume();
  });
}

async function loadUrlWithTimeout(win, targetUrl, timeoutMs = NAV_TIMEOUT_MS) {
  let timer = null;
  try {
    await Promise.race([
      win.loadURL(targetUrl, {
        userAgent:
          "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36 ModestyBrowser/1.0",
      }),
      new Promise((_, reject) => {
        timer = setTimeout(() => {
          try {
            if (!win.isDestroyed()) {
              win.webContents.stop();
            }
          } catch {
            // ignore stop errors
          }
          reject(new Error(`Navigation timed out after ${timeoutMs}ms: ${targetUrl}`));
        }, timeoutMs);
      }),
    ]);
  } finally {
    if (timer) clearTimeout(timer);
  }
}

async function extractPageSnapshot(win, selector) {
  const selJson = JSON.stringify(selector || "body");
  return win.webContents.executeJavaScript(
    `(() => {
      const sel = ${selJson};
      const target = sel === "body" ? (document.body || document.documentElement) : document.querySelector(sel);
      if (!target) {
        return { found: false, title: document.title || "", url: location.href };
      }
      const seen = new Set();
      const links = [];
      for (const a of Array.from(document.querySelectorAll("a[href]"))) {
        const href = a.href || "";
        if (!href.startsWith("http://") && !href.startsWith("https://")) continue;
        if (seen.has(href)) continue;
        seen.add(href);
        const text = (a.innerText || a.textContent || "").replace(/\\s+/g, " ").trim().slice(0, 140);
        links.push({ text: text || href, href });
        if (links.length >= 15) break;
      }
      return {
        found: true,
        title: document.title || "",
        url: location.href,
        html: target.outerHTML || "",
        text: (target.innerText || target.textContent || "").trim(),
        links_top_15: links,
      };
    })()`,
    true
  );
}

async function run() {
  let rawSpec = "";
  try {
    rawSpec = await readTaskSpecFromStdin();
  } catch (err) {
    emitResult({ ok: false, error: err && err.message ? err.message : String(err) });
    app.exit(1);
    return;
  }
  if (!rawSpec) {
    emitResult({ ok: false, error: "Missing task JSON on stdin" });
    app.exit(1);
    return;
  }

  let spec;
  try {
    spec = JSON.parse(rawSpec);
  } catch (err) {
    emitResult({ ok: false, error: `Invalid command JSON: ${err.message}` });
    app.exit(1);
    return;
  }

  const action = String(spec.action || "open");
  const targetUrl = String(spec.url || "");
  const waitMs = Math.max(0, Math.min(Number(spec.wait_ms ?? 1200), 15000));
  const allowLocalhost = Boolean(spec.allow_localhost);
  const width = Math.max(320, Math.min(Number(spec.width ?? 1280), 3840));
  const height = Math.max(240, Math.min(Number(spec.height ?? 800), 2160));

  const urlErr = isBlockedHostnameOrIp(targetUrl, allowLocalhost);
  if (urlErr) {
    emitResult({ ok: false, error: `SSRF blocked: ${urlErr}` });
    app.exit(0);
    return;
  }

  // Non-persistent ephemeral in-memory partition (no disk cookies/cache/storage leakage)
  const isolatedSession = session.fromPartition("mem-" + Date.now(), { cache: false });
  isolatedSession.webRequest.onBeforeRequest((details, callback) => {
    const reqUrl = details.url || "";
    if (reqUrl.startsWith("data:") || reqUrl.startsWith("blob:") || reqUrl === "about:blank") {
      callback({ cancel: false });
      return;
    }
    const blocked = isBlockedHostnameOrIp(reqUrl, allowLocalhost);
    if (blocked) {
      callback({ cancel: true });
      return;
    }
    callback({ cancel: false });
  });

  const win = new BrowserWindow({
    width,
    height,
    show: false,
    webPreferences: {
      session: isolatedSession,
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      offscreen: true,
      webSecurity: true,
    },
  });

  win.webContents.setWindowOpenHandler(() => ({ action: "deny" }));
  win.webContents.on("will-navigate", (event, navUrl) => {
    const blocked = isBlockedHostnameOrIp(navUrl, allowLocalhost);
    if (blocked) {
      event.preventDefault();
    }
  });

  try {
    await loadUrlWithTimeout(win, targetUrl, NAV_TIMEOUT_MS);

    if (action === "open") {
      await sleep(waitMs);
      const snap = await extractPageSnapshot(win, "body");
      emitResult({ ok: true, ...snap });
    } else if (action === "extract") {
      await sleep(waitMs);
      const selector = String(spec.selector || "body");
      const snap = await extractPageSnapshot(win, selector);
      if (!snap.found) {
        emitResult({ ok: false, error: `Selector not found: ${selector}` });
      } else {
        emitResult({ ok: true, selector, ...snap });
      }
    } else if (action === "click") {
      await sleep(Math.min(waitMs, 600));
      const selector = String(spec.selector || "");
      const clickRes = await win.webContents.executeJavaScript(
        `(() => {
          const el = document.querySelector(${JSON.stringify(selector)});
          if (!el) return { found: false };
          el.scrollIntoView({ block: "center", inline: "center" });
          el.click();
          return { found: true, tag: el.tagName };
        })()`,
        true
      );
      if (!clickRes || !clickRes.found) {
        emitResult({ ok: false, error: `Selector not found for click: ${selector}` });
      } else {
        await sleep(waitMs);
        const snap = await extractPageSnapshot(win, "body");
        emitResult({ ok: true, clicked: selector, ...snap });
      }
    } else if (action === "type") {
      await sleep(Math.min(waitMs, 600));
      const selector = String(spec.selector || "");
      const text = String(spec.text ?? "");
      const submit = Boolean(spec.submit);
      const typeRes = await win.webContents.executeJavaScript(
        `(() => {
          const el = document.querySelector(${JSON.stringify(selector)});
          if (!el) return { found: false };
          el.focus();
          const val = ${JSON.stringify(text)};
          const proto = el.tagName === "TEXTAREA"
            ? window.HTMLTextAreaElement.prototype
            : window.HTMLInputElement.prototype;
          const desc = Object.getOwnPropertyDescriptor(proto, "value");
          if (desc && typeof desc.set === "function" && (el.tagName === "INPUT" || el.tagName === "TEXTAREA")) {
            desc.set.call(el, val);
          } else if (el.isContentEditable) {
            el.textContent = val;
          } else {
            el.value = val;
          }
          el.dispatchEvent(new Event("input", { bubbles: true }));
          el.dispatchEvent(new Event("change", { bubbles: true }));
          if (${JSON.stringify(submit)}) {
            const form = el.form || el.closest("form");
            if (form) {
              if (typeof form.requestSubmit === "function") {
                form.requestSubmit();
              } else {
                form.submit();
              }
            } else {
              el.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", code: "Enter", keyCode: 13, bubbles: true }));
              el.dispatchEvent(new KeyboardEvent("keyup", { key: "Enter", code: "Enter", keyCode: 13, bubbles: true }));
            }
          }
          return { found: true, submitted: ${JSON.stringify(submit)} };
        })()`,
        true
      );
      if (!typeRes || !typeRes.found) {
        emitResult({ ok: false, error: `Selector not found for type: ${selector}` });
      } else {
        await sleep(waitMs);
        const snap = await extractPageSnapshot(win, "body");
        emitResult({ ok: true, typed_selector: selector, submitted: submit, ...snap });
      }
    } else if (action === "screenshot") {
      await sleep(waitMs);
      const outputPath = String(spec.output_path || "");
      if (!outputPath) {
        emitResult({ ok: false, error: "Missing output_path for screenshot" });
      } else {
        fs.mkdirSync(path.dirname(outputPath), { recursive: true });
        const img = await win.webContents.capturePage();
        fs.writeFileSync(outputPath, img.toPNG());
        const title = await win.webContents.executeJavaScript("document.title || ''", true);
        const finalUrl = win.webContents.getURL();
        emitResult({ ok: true, path: outputPath, title, url: finalUrl });
      }
    } else {
      emitResult({ ok: false, error: `Unknown browser action: ${action}` });
    }
  } catch (err) {
    emitResult({ ok: false, error: err && err.message ? err.message : String(err) });
  } finally {
    try {
      if (!win.isDestroyed()) {
        win.destroy();
      }
    } catch {
      // ignore teardown errors
    }
    app.exit(0);
  }
}

app.whenReady().then(run).catch((err) => {
  emitResult({ ok: false, error: err && err.message ? err.message : String(err) });
  app.exit(1);
});
