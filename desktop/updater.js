// Pure Node helper for Modesty Desktop self-update checks, SHA-256 verification, and downloads.
const crypto = require('crypto');
const fs = require('fs');
const http = require('http');
const https = require('https');
const path = require('path');

function mapOs(platform = process.platform) {
  if (platform === 'win32') return 'windows';
  if (platform === 'darwin') return 'macos';
  return 'linux';
}

function mapArch(arch = process.arch) {
  if (arch === 'x64') return 'x86_64';
  if (arch === 'arm64') return 'aarch64';
  return String(arch || 'x86_64').toLowerCase();
}

function getDesktopPlatformTarget(platform = process.platform, arch = process.arch) {
  return `desktop-${mapOs(platform)}-${mapArch(arch)}`;
}

function getServerPlatformTarget(platform = process.platform, arch = process.arch) {
  return `server-${mapOs(platform)}-${mapArch(arch)}`;
}

function sanitizeSegment(raw, fallback = 'update') {
  const cleaned = String(raw || '').trim().replace(/[^A-Za-z0-9._+-]/g, '_');
  if (!cleaned || cleaned === '.' || cleaned === '..' || cleaned.includes('..')) {
    return fallback;
  }
  return cleaned.slice(0, 128);
}

function resolveUpdateDownloadUrl(apiBase, rawPathOrUrl) {
  const raw = String(rawPathOrUrl || '').trim();
  if (!raw) throw new Error('Missing update download URL');
  let parsed;
  if (/^https?:\/\//i.test(raw)) {
    parsed = new URL(raw);
  } else if (raw.startsWith('/')) {
    const base = String(apiBase || '').trim().replace(/\/+$/, '');
    if (!base) throw new Error('Missing gateway API base URL');
    parsed = new URL(raw, `${base}/`);
  } else {
    throw new Error('Update URL must be http(s) or a gateway-relative path');
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    throw new Error(`Unsupported update URL protocol: ${parsed.protocol}`);
  }
  return parsed.toString();
}

function sha256File(filePath) {
  return new Promise((resolve, reject) => {
    const hash = crypto.createHash('sha256');
    const stream = fs.createReadStream(filePath);
    let bytes = 0;
    stream.on('data', (chunk) => {
      bytes += chunk.length;
      hash.update(chunk);
    });
    stream.on('error', reject);
    stream.on('end', () => resolve({ sha256: hash.digest('hex'), bytes }));
  });
}

function downloadAndVerifyUpdate({
  url,
  destDir,
  filename,
  expectedSha256 = '',
  token = '',
  apiBase = '',
  onProgress = null,
  maxRedirects = 3,
}) {
  return new Promise((resolve, reject) => {
    fs.mkdirSync(destDir, { recursive: true });
    const safeName = sanitizeSegment(filename, 'modesty-update.bin');
    const finalPath = path.join(destDir, safeName);
    const tmpPath = path.join(destDir, `.${safeName}.${Date.now()}.part`);

    const cleanupTmp = () => {
      try { fs.unlinkSync(tmpPath); } catch {}
    };

    const requestUrl = (targetUrl, redirectsLeft) => {
      let parsed;
      try {
        parsed = new URL(targetUrl);
      } catch (e) {
        cleanupTmp();
        return reject(e);
      }
      const mod = parsed.protocol === 'https:' ? https : http;
      const headers = { 'User-Agent': 'Modesty-Desktop-Updater' };
      if (token && apiBase) {
        try {
          if (new URL(apiBase).origin === parsed.origin) {
            headers.Authorization = `Bearer ${token}`;
          }
        } catch {}
      }

      const req = mod.get(parsed, { headers }, (res) => {
        const status = Number(res.statusCode || 0);
        if ([301, 302, 303, 307, 308].includes(status) && res.headers.location) {
          res.resume();
          if (redirectsLeft <= 0) {
            cleanupTmp();
            return reject(new Error('Too many redirects while downloading update'));
          }
          const nextUrl = new URL(res.headers.location, parsed).toString();
          return requestUrl(nextUrl, redirectsLeft - 1);
        }
        if (status < 200 || status >= 300) {
          res.resume();
          cleanupTmp();
          return reject(new Error(`Update download failed (HTTP ${status})`));
        }

        const totalBytes = Number(res.headers['content-length'] || 0);
        const headerSha = String(res.headers['x-modesty-sha256'] || '').trim().toLowerCase();
        const wantSha = String(expectedSha256 || headerSha || '').trim().toLowerCase();
        const hash = crypto.createHash('sha256');
        const out = fs.createWriteStream(tmpPath);
        let receivedBytes = 0;

        res.on('data', (chunk) => {
          receivedBytes += chunk.length;
          hash.update(chunk);
          if (typeof onProgress === 'function') {
            onProgress({ receivedBytes, totalBytes });
          }
        });

        res.pipe(out);

        out.on('finish', () => {
          out.close(() => {
            const actualSha = hash.digest('hex').toLowerCase();
            if (wantSha && actualSha !== wantSha) {
              cleanupTmp();
              return reject(
                new Error(`SHA-256 verification failed (expected ${wantSha.slice(0, 12)}…, got ${actualSha.slice(0, 12)}…)`)
              );
            }
            try {
              fs.renameSync(tmpPath, finalPath);
            } catch (renameErr) {
              cleanupTmp();
              return reject(renameErr);
            }
            resolve({
              savedPath: finalPath,
              sha256: actualSha,
              verified: Boolean(wantSha),
              bytes: receivedBytes,
            });
          });
        });

        out.on('error', (err) => {
          cleanupTmp();
          reject(err);
        });
        res.on('error', (err) => {
          cleanupTmp();
          reject(err);
        });
      });

      req.setTimeout(120_000, () => {
        req.destroy(new Error('Update download timed out'));
      });
      req.on('error', (err) => {
        cleanupTmp();
        reject(err);
      });
    };

    requestUrl(url, maxRedirects);
  });
}

module.exports = {
  getDesktopPlatformTarget,
  getServerPlatformTarget,
  sanitizeSegment,
  resolveUpdateDownloadUrl,
  sha256File,
  downloadAndVerifyUpdate,
};
