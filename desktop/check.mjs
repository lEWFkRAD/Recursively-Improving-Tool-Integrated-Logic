// Cross-platform syntax check for the desktop renderer & widget JS files.
import { readdirSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = dirname(fileURLToPath(import.meta.url));

const files = [
  'widget/widget.js',
  'renderer/app.js',
  ...readdirSync(join(DESKTOP, 'renderer', 'modules'))
    .filter((f) => f.endsWith('.js'))
    .sort()
    .map((f) => join('renderer', 'modules', f)),
];

for (const f of files) {
  const r = spawnSync(process.execPath, ['--check', join(DESKTOP, f)], { stdio: 'inherit' });
  if (r.status !== 0) {
    console.error(`syntax check failed: ${f}`);
    process.exit(r.status ?? 1);
  }
}
console.log(`syntax ok: ${files.length} files`);
