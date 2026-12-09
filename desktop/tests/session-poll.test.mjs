import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DESKTOP = path.resolve(__dirname, '..');

function read(rel) {
  return fs.readFileSync(path.join(DESKTOP, rel), 'utf8');
}

// MOD-39: session list + open conversation must stay fresh across devices.
test('MOD-39 session poll reuses the backoff/visibility machinery', () => {
  const app = read('renderer/app.js');

  // A sessions poll timer must exist alongside status/models polls...
  assert.match(app, /sessionsPollTimer/, 'session list poll needs its own timer');
  assert.match(app, /scheduleSessionsPoll\(\)/, 'session poll must be scheduled');

  // ...with truncated exponential backoff, not a fixed interval...
  assert.match(
    app,
    /backoffDelay\(12000,\s*120000,\s*sessionsFailCount\)/,
    'session poll must use the shared backoffDelay with its own fail counter'
  );

  // ...and pause while the window is hidden, resuming on visibilitychange.
  const visIdx = app.indexOf("addEventListener('visibilitychange'");
  assert.ok(visIdx > 0, 'visibilitychange handler must exist');
  const visBlock = app.slice(visIdx, visIdx + 900);
  assert.match(visBlock, /clearTimeout\(sessionsPollTimer\)/, 'hidden window must stop the session poll');
  assert.match(visBlock, /scheduleSessionsPoll\(\)/, 'visible window must restart the session poll');
});

test('MOD-39 cross-device sync never clobbers local state', () => {
  const app = read('renderer/app.js');

  const idx = app.indexOf('async function syncOpenSessionFromPoll');
  assert.ok(idx > 0, 'syncOpenSessionFromPoll must exist');
  const body = app.slice(idx, idx + 1600);

  // Never re-render while a local stream is in flight...
  assert.match(body, /if \(!currentSession \|\| busy\) return;/, 'must skip while busy streaming');

  // ...and a filtered session list must not look like a remote delete.
  assert.match(body, /if \(q\) return;/, 'active search must suppress the deleted-session path');

  // Remote deletes mirror the local delete teardown.
  assert.match(body, /sessionEpoch\+\+/, 'remote delete must bump sessionEpoch');
  assert.match(body, /resetChatView\(\)/, 'remote delete must reset the chat view');

  // Re-render only when the freshness signature actually changed.
  assert.match(body, /sig === renderedSessionSig\) return;/, 'no-op when nothing changed');
});

test('MOD-39 freshness baseline stays aligned after local turns', () => {
  const app = read('renderer/app.js');

  // selectSession records what it rendered so the poll can compare.
  assert.match(app, /renderedSessionSig = curSess \? `\$\{curSess\.message_count\}:\$\{curSess\.updated_at\}` : '';/,
    'selectSession must record the rendered freshness signature');

  // Turn completion realigns the baseline so a local turn does not
  // trigger an immediate poll re-render.
  assert.match(app, /syncRenderedSessionSig\(\)/, 'turn completion must realign the freshness baseline');

  // send()'s finally block realigns after clean completion and reconciles
  // from poll if the stream dropped early while still on the same session.
  const sendIdx = app.indexOf('async function send()');
  const sendEnd = app.indexOf('\n/* ── Memory View', sendIdx);
  assert.ok(sendIdx > 0 && sendEnd > sendIdx, 'send() must exist');
  const sendBody = app.slice(sendIdx, sendEnd);
  assert.match(sendBody, /await refreshSessions\(\);/,
    'send() finally must refresh sessions before updating freshness baseline');
  assert.match(sendBody, /if\s*\(!streamFailed\s*&&\s*streamResult\?\.sawDone\)\s*\{[\s\S]*?syncRenderedSessionSig\(\);/,
    'send() finally must stamp rendered signature after a clean done event');
  assert.match(sendBody, /syncOpenSessionFromPoll\(\);/,
    'send() finally must reconcile open session when stream exits without done');
});

test('MOD-39 refreshSessions reports success for backoff accounting', () => {
  const app = read('renderer/app.js');
  const idx = app.indexOf('async function refreshSessions');
  assert.ok(idx > 0, 'refreshSessions must exist');
  const body = app.slice(idx, idx + 2600);
  assert.match(body, /return true;/, 'refreshSessions must return true on success');
  assert.match(body, /return false;/, 'refreshSessions must return false on failure for backoff');
});