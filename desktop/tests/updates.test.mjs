import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const {
  getDesktopPlatformTarget,
  getServerPlatformTarget,
  sanitizeSegment,
  resolveUpdateDownloadUrl,
  downloadAndVerifyUpdate,
} = require('../updater.js');

test('maps platform and architecture targets to Rust conventions', () => {
  assert.equal(getDesktopPlatformTarget('win32', 'x64'), 'desktop-windows-x86_64');
  assert.equal(getDesktopPlatformTarget('darwin', 'arm64'), 'desktop-macos-aarch64');
  assert.equal(getServerPlatformTarget('linux', 'x64'), 'server-linux-x86_64');
});

test('validates download URLs and blocks unsafe schemes', () => {
  assert.equal(
    resolveUpdateDownloadUrl('http://127.0.0.1:8790', '/api/updates/download/desktop/0.2.0/app.zip'),
    'http://127.0.0.1:8790/api/updates/download/desktop/0.2.0/app.zip'
  );
  assert.throws(() => resolveUpdateDownloadUrl('http://127.0.0.1:8790', 'file:///etc/passwd'));
  assert.throws(() => resolveUpdateDownloadUrl('http://127.0.0.1:8790', 'javascript:alert(1)'));
  assert.equal(sanitizeSegment('../evil.exe'), 'update');
});

test('downloads artifact and enforces SHA-256 verification fail-closed', async () => {
  const payload = Buffer.from('modesty-update-binary-payload-v0.2.0');
  const expectedSha = crypto.createHash('sha256').update(payload).digest('hex');

  const server = http.createServer((req, res) => {
    res.writeHead(200, {
      'Content-Type': 'application/octet-stream',
      'Content-Length': String(payload.length),
      'X-Modesty-Sha256': expectedSha,
    });
    res.end(payload);
  });

  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const { port } = server.address();
  const url = `http://127.0.0.1:${port}/api/updates/download/desktop/0.2.0/modesty.zip`;
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'modesty-upd-test-'));

  try {
    const ok = await downloadAndVerifyUpdate({
      url,
      destDir: tmpDir,
      filename: 'modesty.zip',
      expectedSha256: expectedSha,
    });
    assert.equal(ok.verified, true);
    assert.equal(ok.sha256, expectedSha);
    assert.equal(fs.readFileSync(ok.savedPath).toString(), payload.toString());

    await assert.rejects(
      () =>
        downloadAndVerifyUpdate({
          url,
          destDir: tmpDir,
          filename: 'bad.zip',
          expectedSha256: '0'.repeat(64),
        }),
      /SHA-256 verification failed/
    );
    assert.equal(fs.existsSync(path.join(tmpDir, 'bad.zip')), false);
  } finally {
    server.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
