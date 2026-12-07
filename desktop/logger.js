const fs = require('fs');
const os = require('os');
const path = require('path');

const DEFAULT_MAX_BYTES = 2 * 1024 * 1024;
const DEFAULT_MAX_FILES = 3;
const MAX_LINE_CHARS = 4096;

const SECRET_PATTERNS = [
  /(\bBearer\s+)[^\s"',;}{]+/gi,
  /(\bBasic\s+)[^\s"',;}{]+/gi,
  /(\b(?:access_token|refresh_token|api[_-]?key|gatewayToken|client_secret|authorization|x-csrf-token|x-basalt-kernel-token)\s*[=:]\s*["']?)[^\s"',;}{]+/gi,
  /\b(?:sk-[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9_]{16,}|github_pat_[A-Za-z0-9_]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16})\b/g,
];

function scrubSecrets(raw) {
  let text = String(raw == null ? '' : raw);
  for (const re of SECRET_PATTERNS) {
    text = text.replace(re, (match, prefix) => {
      if (typeof prefix === 'string' && prefix.length > 0) {
        return `${prefix}[REDACTED]`;
      }
      return '[REDACTED]';
    });
  }
  return text;
}

function formatExtra(extra) {
  if (extra == null) return '';
  if (extra instanceof Error) {
    return extra.stack || extra.message || String(extra);
  }
  if (typeof extra === 'string') return extra;
  try {
    return JSON.stringify(extra);
  } catch {
    return String(extra);
  }
}

function rotateIfNeeded(filePath, maxBytes, maxFiles) {
  try {
    const st = fs.statSync(filePath);
    if (st.size < maxBytes) return;
  } catch {
    return;
  }
  try {
    for (let i = maxFiles; i >= 1; i -= 1) {
      const src = i === 1 ? filePath : `${filePath}.${i - 1}`;
      const dst = `${filePath}.${i}`;
      if (fs.existsSync(src)) {
        try {
          if (fs.existsSync(dst)) fs.unlinkSync(dst);
        } catch {}
        fs.renameSync(src, dst);
      }
    }
  } catch {
    // Best-effort rotation; never crash the app because logging failed.
  }
}

function createLogger(tag, opts = {}) {
  const dir = opts.dir || path.join(os.homedir(), '.modesty', 'logs');
  const fileName = opts.fileName || `${tag}.log`;
  const filePath = path.join(dir, fileName);
  const maxBytes = Number.isFinite(opts.maxBytes) && opts.maxBytes > 0 ? opts.maxBytes : DEFAULT_MAX_BYTES;
  const maxFiles = Number.isFinite(opts.maxFiles) && opts.maxFiles >= 1 ? Math.floor(opts.maxFiles) : DEFAULT_MAX_FILES;
  const mirrorConsole = opts.mirrorConsole !== false;

  let dirReady = false;

  function ensureDir() {
    if (dirReady) return true;
    try {
      fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
      try {
        fs.chmodSync(dir, 0o700);
      } catch {}
      dirReady = true;
      return true;
    } catch {
      return false;
    }
  }

  function write(level, message, extra) {
    const ts = new Date().toISOString();
    const extraStr = formatExtra(extra);
    const combined = extraStr ? `${message} | ${extraStr}` : String(message || '');
    let scrubbed = scrubSecrets(combined).replace(/\r?\n/g, ' \\n ');
    if (scrubbed.length > MAX_LINE_CHARS) {
      scrubbed = `${scrubbed.slice(0, MAX_LINE_CHARS)}…[truncated]`;
    }
    const line = `[${ts}] [${level}] [${tag}] ${scrubbed}\n`;

    if (ensureDir()) {
      rotateIfNeeded(filePath, maxBytes, maxFiles);
      try {
        fs.appendFileSync(filePath, line, { mode: 0o600 });
      } catch {
        // Never throw from logger
      }
    }

    if (mirrorConsole) {
      if (level === 'ERROR') {
        console.error(`[${tag}] ${scrubbed}`);
      } else if (level === 'WARN') {
        console.warn(`[${tag}] ${scrubbed}`);
      } else {
        console.log(`[${tag}] ${scrubbed}`);
      }
    }
  }

  function attachProcessHooks(app) {
    process.on('uncaughtException', (err) => {
      write('ERROR', 'uncaughtException', err);
    });
    process.on('unhandledRejection', (reason) => {
      write('ERROR', 'unhandledRejection', reason instanceof Error ? reason : String(reason));
    });
    if (app && typeof app.on === 'function') {
      app.on('child-process-gone', (_event, details) => {
        write('ERROR', 'child-process-gone', {
          type: details?.type,
          reason: details?.reason,
          exitCode: details?.exitCode,
          serviceName: details?.serviceName,
          name: details?.name,
        });
      });
    }
  }

  function attachWebContentsHooks(webContents, label = 'renderer') {
    if (!webContents || typeof webContents.on !== 'function') return;
    webContents.on('render-process-gone', (_event, details) => {
      write('ERROR', `${label}:render-process-gone`, {
        reason: details?.reason,
        exitCode: details?.exitCode,
      });
    });
    webContents.on('did-fail-load', (_event, errorCode, errorDescription, validatedURL, isMainFrame) => {
      write('ERROR', `${label}:did-fail-load`, {
        errorCode,
        errorDescription,
        validatedURL,
        isMainFrame,
      });
    });
    webContents.on('unresponsive', () => {
      write('WARN', `${label}:unresponsive`);
    });
    webContents.on('console-message', (_event, level, message, line, sourceId) => {
      // Electron console-message levels: 0=verbose, 1=info, 2=warning, 3=error
      if (level >= 2) {
        const lvl = level >= 3 ? 'ERROR' : 'WARN';
        const src = sourceId ? `${path.basename(sourceId)}:${line}` : `line:${line}`;
        write(lvl, `${label}:console (${src})`, message);
      }
    });
  }

  return {
    filePath,
    info: (msg, extra) => write('INFO', msg, extra),
    warn: (msg, extra) => write('WARN', msg, extra),
    error: (msg, extra) => write('ERROR', msg, extra),
    attachProcessHooks,
    attachWebContentsHooks,
  };
}

module.exports = {
  createLogger,
  scrubSecrets,
};
