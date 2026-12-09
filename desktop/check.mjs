// Cross-platform syntax check for the desktop app (npm runs scripts
// through cmd.exe on Windows, so the old sh `for` loop failed there).
import { readdirSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';

const files = [
  'main.js', 'logger.js', 'updater.js', 'preload.js', 'widget-main.js', 'linux-display.js',
  'widget-preload.js', 'widget/widget.js', 'renderer/app.js',
  ...readdirSync('renderer/modules')
    .filter((f) => f.endsWith('.js'))
    .sort()
    .map((f) => join('renderer', 'modules', f)),
];

for (const f of files) {
  const r = spawnSync(process.execPath, ['--check', f], { stdio: 'inherit' });
  if (r.status !== 0) {
    console.error(`syntax check failed: ${f}`);
    process.exit(r.status ?? 1);
  }
}
console.log(`syntax ok: ${files.length} files`);
