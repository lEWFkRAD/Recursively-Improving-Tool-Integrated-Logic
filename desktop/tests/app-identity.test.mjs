import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DESKTOP = path.resolve(__dirname, '..');
const require = createRequire(import.meta.url);
const { APP_USER_MODEL_ID, WIDGET_APP_USER_MODEL_ID } = require('../app-identity.js');

function read(rel) {
  return fs.readFileSync(path.join(DESKTOP, rel), 'utf8');
}

test('AppUserModelIDs are stable, distinct, and valid', () => {
  assert.equal(APP_USER_MODEL_ID, 'com.onyxisystems.modesty', 'Changing the ID orphans existing taskbar pins');
  assert.notEqual(APP_USER_MODEL_ID, WIDGET_APP_USER_MODEL_ID);
  for (const id of [APP_USER_MODEL_ID, WIDGET_APP_USER_MODEL_ID]) {
    // Windows limit: 128 chars, no spaces.
    assert.ok(id.length <= 128 && !/\s/.test(id), `invalid AppUserModelID: ${id}`);
  }
});

test('main and widget set their AppUserModelID before creating windows', () => {
  for (const [file, constName] of [
    ['main.js', 'APP_USER_MODEL_ID'],
    ['widget-main.js', 'WIDGET_APP_USER_MODEL_ID'],
  ]) {
    const src = read(file);
    const call = src.indexOf(`app.setAppUserModelId(${constName})`);
    assert.ok(call >= 0, `${file} must call app.setAppUserModelId(${constName})`);
    const firstWindow = src.indexOf('new BrowserWindow(');
    assert.ok(firstWindow < 0 || call < firstWindow, `${file} must set the ID before any BrowserWindow`);
  }
});
