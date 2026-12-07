import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { createLogger, scrubSecrets } = require('../logger.js');

test('scrubSecrets redacts bearer tokens, API keys, and credential pairs', () => {
  const raw = 'Authorization: Bearer secret_abc1234567890 api_key=sk-test1234567890abcdef ghp_1234567890abcdef123456';
  const scrubbed = scrubSecrets(raw);
  assert.ok(!scrubbed.includes('secret_abc1234567890'));
  assert.ok(!scrubbed.includes('sk-test1234567890abcdef'));
  assert.ok(!scrubbed.includes('ghp_1234567890abcdef123456'));
  assert.ok(scrubbed.includes('[REDACTED]'));
});

test('createLogger writes 0o600 logs, scrubs secrets, and rotates archives', () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'modesty-logger-test-'));
  try {
    const log = createLogger('desktop-test', {
      dir: tmpDir,
      fileName: 'desktop.log',
      maxBytes: 180,
      maxFiles: 2,
      mirrorConsole: false,
    });

    log.info('startup ok', { token: 'Bearer super_secret_token_999' });
    log.error('boom one', new Error('failed with api_key=my_secret_value_123'));
    log.warn('boom two', 'x'.repeat(120));
    log.error('boom three', 'y'.repeat(120));

    assert.ok(fs.existsSync(log.filePath));
    assert.ok(fs.existsSync(`${log.filePath}.1`), 'expected rotated .1 archive');

    const mode = fs.statSync(log.filePath).mode & 0o777;
    if (process.platform !== 'win32') {
      assert.equal(mode, 0o600);
    }

    const combined = [log.filePath, `${log.filePath}.1`, `${log.filePath}.2`]
      .filter((p) => fs.existsSync(p))
      .map((p) => fs.readFileSync(p, 'utf8'))
      .join('\n');

    assert.ok(!combined.includes('super_secret_token_999'));
    assert.ok(!combined.includes('my_secret_value_123'));
    assert.ok(combined.includes('[REDACTED]'));
    assert.ok(combined.includes('[ERROR] [desktop-test]'));
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
