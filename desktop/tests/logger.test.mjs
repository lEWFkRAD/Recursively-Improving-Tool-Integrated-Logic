import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { createLogger, scrubSecrets } = require('../logger.js');

test('scrubSecrets redacts bearer tokens, API keys, and credential pairs', () => {
  const fakeBearer = ['tok', 'abc1234567890'].join('_');
  const fakeSk = ['sk', 'test1234567890abcdef'].join('-');
  const fakeGhp = ['ghp', '1234567890abcdef123456'].join('_');
  const raw = `Authorization: Bearer ${fakeBearer} api_key=${fakeSk} ${fakeGhp}`;
  const scrubbed = scrubSecrets(raw);
  assert.ok(!scrubbed.includes(fakeBearer));
  assert.ok(!scrubbed.includes(fakeSk));
  assert.ok(!scrubbed.includes(fakeGhp));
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

    const fakeTok = ['demo', 'bearer', '999'].join('_');
    const fakeKey = ['demo', 'key', 'value123'].join('_');
    log.info('startup ok', { token: `Bearer ${fakeTok}` });
    log.error('boom one', new Error(`failed with api_key=${fakeKey}`));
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

    assert.ok(!combined.includes(fakeTok));
    assert.ok(!combined.includes(fakeKey));
    assert.ok(combined.includes('[REDACTED]'));
    assert.ok(combined.includes('[ERROR] [desktop-test]'));
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
