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

function sliceFunction(src, signature) {
  const start = src.indexOf(signature);
  assert.ok(start >= 0, `Could not locate ${signature}`);
  const braceStart = src.indexOf('{', start);
  assert.ok(braceStart >= 0, `Could not locate body for ${signature}`);
  let depth = 0;
  let inSingle = false;
  let inDouble = false;
  let inTemplate = false;
  let escaped = false;
  for (let i = braceStart; i < src.length; i++) {
    const ch = src[i];
    if (escaped) {
      escaped = false;
      continue;
    }
    if (ch === '\\' && (inSingle || inDouble || inTemplate)) {
      escaped = true;
      continue;
    }
    if (!inDouble && !inTemplate && ch === "'") {
      inSingle = !inSingle;
      continue;
    }
    if (!inSingle && !inTemplate && ch === '"') {
      inDouble = !inDouble;
      continue;
    }
    if (!inSingle && !inDouble && ch === '`') {
      inTemplate = !inTemplate;
      continue;
    }
    if (inSingle || inDouble || inTemplate) continue;
    if (ch === '{') depth++;
    else if (ch === '}') {
      depth--;
      if (depth === 0) return src.slice(start, i + 1);
    }
  }
  assert.fail(`Unclosed function body for ${signature}`);
}

test('Switching sessions or creating a new chat never aborts in-flight desktop streams', () => {
  const app = read('renderer/app.js');

  const selectBody = sliceFunction(app, 'async function selectSession(id, label)');
  assert.doesNotMatch(
    selectBody,
    /\.abort\s*\(/,
    'selectSession must not abort active streams when switching sessions'
  );
  assert.match(
    selectBody,
    /syncCurrentSessionStreamUi\(\)/,
    'selectSession must sync streaming UI to the newly selected session'
  );
  assert.match(
    selectBody,
    /let liveStream = getSessionStream\(id\)/,
    'selectSession must re-attach an active background stream when switching back'
  );
  assert.match(
    selectBody,
    /chat\.appendChild\(liveStream\.row\)/,
    'selectSession must re-attach the live assistant row when returning to a running session'
  );

  const newChatBody = sliceFunction(app, 'async function createNewChat()');
  assert.doesNotMatch(
    newChatBody,
    /\.abort\s*\(/,
    'createNewChat must not abort active streams in the session being left'
  );
  assert.match(
    newChatBody,
    /syncCurrentSessionStreamUi\(\)/,
    'createNewChat must reset streaming UI for the new empty session without stopping background turns'
  );
});

test('consumeSseStream keeps streaming in background and only stops on explicit cancellation', () => {
  const app = read('renderer/app.js');
  const start = app.indexOf('async function consumeSseStream(res, onToolExecuted, streamCtx = null)');
  const end = app.indexOf('\nfunction makeApprovalCard(', start);
  assert.ok(start > 0 && end > start, 'Could not locate consumeSseStream');
  const consumeBody = app.slice(start, end);

  assert.match(consumeBody, /isCancelledStream/, 'consumeSseStream must check explicit cancellation');
  assert.match(consumeBody, /isVisibleSession/, 'consumeSseStream must separate visibility from cancellation');
  assert.doesNotMatch(
    consumeBody,
    /isStaleStream\s*\(\)/,
    'consumeSseStream must not abort/drop frames when sessionEpoch advances on session switch'
  );
  assert.match(
    consumeBody,
    /detached:\s*!isVisibleSession\(\)/,
    'consumeSseStream must create a detached row when stream starts while another session is open'
  );
});

test('Sidebar reflects running sessions and explicit stop/delete cancels only target session', () => {
  const app = read('renderer/app.js');
  const css = read('renderer/styles.css');

  assert.match(app, /const activeSessionStreams = new Map\(\)/, 'app.js must track active streams per session');
  assert.match(app, /session-running-dot/, 'refreshSessions must render running indicator for active sessions');
  assert.match(css, /\.session-running-dot\s*\{/, 'styles.css must style .session-running-dot');

  const stopBody = sliceFunction(app, 'function stopSessionStream(sessionId, cancelBackend = true)');
  assert.match(stopBody, /\/api\/sessions\/\$\{encodeURIComponent\(sessionId\)\}\/cancel/, 'stopSessionStream must cancel target session on backend');
  assert.match(stopBody, /entry\.abort\.abort\(\)/, 'stopSessionStream must abort target session stream');
});

test('Split-Chat detaches streams on pane switch/close instead of aborting running sessions', () => {
  const sc = read('renderer/modules/split-chat.js');

  assert.match(sc, /const activePaneStreams = new Map\(\)/, 'split-chat must track active streams per session');

  const loadBody = sliceFunction(sc, 'async function loadPaneSession(pane, id, title)');
  assert.doesNotMatch(loadBody, /\.abort\?\.\s*abort\s*\(/, 'loadPaneSession must not abort the stream of the session being switched away from');
  assert.match(loadBody, /detachPaneStream\(pane\)/, 'loadPaneSession must detach the previous session stream cleanly');
  assert.match(loadBody, /col\.appendChild\(liveEntry\.row\)/, 'loadPaneSession must re-attach live stream row when returning to a running session');

  const closePaneBody = sliceFunction(sc, 'async function closePane(targetUid)');
  assert.doesNotMatch(closePaneBody, /\.abort\?\.\s*abort\s*\(/, 'closePane must detach rather than abort running streams');
  assert.match(closePaneBody, /detachPaneStream\(/, 'closePane must detach streams when closing a pane');

  const closeAllBody = sliceFunction(sc, 'function close()');
  assert.doesNotMatch(closeAllBody, /\.abort\?\.\s*abort\s*\(/, 'close() must detach rather than abort running streams');
});

test('Desktop reflects backend-active turns and reconciles split panes on missing done', () => {
  const app = read('renderer/app.js');
  const sc = read('renderer/modules/split-chat.js');

  const syncUiBody = sliceFunction(app, 'function syncCurrentSessionStreamUi()');
  assert.match(
    syncUiBody,
    /backendActiveSessions\.has\(currentSession\)/,
    'syncCurrentSessionStreamUi must reflect server-active sessions when local SSE dropped'
  );

  const pollBody = sliceFunction(app, 'async function pollStatus(force = false)');
  assert.match(
    pollBody,
    /finishedSessions/,
    'pollStatus must detect sessions transitioning out of backendActiveSessions'
  );
  assert.match(
    pollBody,
    /syncOpenSessionFromPoll\(\)/,
    'pollStatus must immediately reconcile the open session once the backend finishes'
  );
  assert.match(
    pollBody,
    /onBackendActiveSessionsChanged/,
    'pollStatus must notify SplitChat of backend-active session transitions'
  );

  const consumeStart = sc.indexOf('async function consumePaneStream(streamEntry, res, startedAt)');
  const consumeEnd = sc.indexOf('\n    async function sendInPane(', consumeStart);
  assert.ok(consumeStart > 0 && consumeEnd > consumeStart, 'Could not locate consumePaneStream');
  const consumePaneBody = sc.slice(consumeStart, consumeEnd);
  assert.match(consumePaneBody, /return\s*\{\s*sawDone,\s*sawError\s*\}/, 'consumePaneStream must report sawDone/sawError');

  const sendPaneBody = sliceFunction(sc, 'async function sendInPane(pane)');
  const finalizePaneBody = sliceFunction(sc, 'function finalizePaneStream(');
  assert.match(sendPaneBody, /finalizePaneStream\(/, 'sendInPane must finalize streams via finalizePaneStream');
  assert.match(
    finalizePaneBody,
    /!streamResult\?\.sawDone\s*\|\|\s*streamFailed/,
    'finalizePaneStream must detect streams that closed without a terminal done event'
  );
  assert.match(
    finalizePaneBody,
    /loadPaneSession\(attachedPane,\s*finalSid/,
    'finalizePaneStream must reconcile the pane transcript from the gateway when done was missed'
  );
});
