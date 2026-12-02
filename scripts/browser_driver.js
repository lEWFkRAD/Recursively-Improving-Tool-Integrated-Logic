"use strict";

/**
 * Headless Electron driver for Modesty Browser MCP.
 *
 * Reads a JSON task specification from process.env.MODESTY_BROWSER_CMD_JSON,
 * opens a sandboxed offscreen BrowserWindow (contextIsolation: true,
 * nodeIntegration: false, sandbox: true), performs the requested action,
 * and prints a single result line prefixed with __MODESTY_BROWSER_RESULT__:
 */

const fs = require("fs");
const path = require("path");
const { app, BrowserWindow, session } = require("electron");

const RESULT_PREFIX = "__MODESTY_BROWSER_RESULT__:";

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

  // IPv4-mapped IPv6 literal normalization
  if (host.startsWith("::ffff:")) {
    host = host.slice(7);
  }

  if (host === "::1" || host === "0:0:0:0:0:0:0:1") {
    return allowLocalhost ? null : "Loopback IPv6 blocked (set allow_localhost=true to permit)";
  }
  if (host === "::" || host === "0.0.0.0") {
    return "Unspecified IP address blocked";
  }
  if (host.startsWith("fe80:") || host.startsWith("fc") || host.startsWith("fd")) {
    return `Private or link-local IPv6 blocked: ${host}`;
  }

  const ipv4Match = host.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (ipv4Match) {
    const octets = ipv4Match.slice(1).map((x) => Number(x));
    if (octets.some((n) => n < 0 || n > 255)) {
      return `Invalid IPv4 address: ${host}`;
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
  }

  return null;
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
  const rawSpec = process.env.MODESTY_BROWSER_CMD_JSON || "";
  if (!rawSpec) {
    emitResult({ ok: false, error: "Missing MODESTY_BROWSER_CMD_JSON" });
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

  // Defense-in-depth request filtering against redirect-based SSRF
  const defaultSession = session.defaultSession;
  defaultSession.webRequest.onBeforeRequest((details, callback) => {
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
    await win.loadURL(targetUrl, {
      userAgent:
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36 ModestyBrowser/1.0",
    });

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
