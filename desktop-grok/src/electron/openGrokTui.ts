/**
 * Launch the Modesty interactive TUI in the system terminal.
 */
import { execFile } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

export type OpenGrokTuiResult =
  | { ok: true }
  | { ok: false; error: string };

function shellSingleQuote(value: string): string {
  return `'${value.replace(/'/g, `'\\''`)}'`;
}

function findModestyCli(): string {
  const candidates = [
    path.resolve("/home/jeffrey-watts/modesty/target/release/modesty"),
    path.resolve("/home/jeffrey-watts/.local/bin/modesty-cli"),
  ];
  for (const p of candidates) {
    if (existsSync(p)) return p;
  }
  return "modesty";
}

function buildLaunchCommand(cwd?: string | null): string {
  const bin = shellSingleQuote(findModestyCli());
  const launch = `exec ${bin} tui`;
  if (cwd && cwd.length > 0) {
    return `cd ${shellSingleQuote(cwd)} && ${launch}`;
  }
  return launch;
}

async function openLinux(cmd: string): Promise<void> {
  const candidates: Array<{ bin: string; args: string[] }> = [
    { bin: "x-terminal-emulator", args: ["-e", "bash", "-lc", cmd] },
    { bin: "gnome-terminal", args: ["--", "bash", "-lc", cmd] },
    { bin: "konsole", args: ["-e", "bash", "-lc", cmd] },
    { bin: "xterm", args: ["-e", "bash", "-lc", cmd] },
  ];
  let lastError: unknown = null;
  for (const c of candidates) {
    try {
      await execFileAsync(c.bin, c.args, { timeout: 10_000 });
      return;
    } catch (e) {
      lastError = e;
    }
  }
  throw lastError instanceof Error
    ? lastError
    : new Error("No supported terminal emulator found");
}

export async function openGrokTui(
  cwd?: string | null,
): Promise<OpenGrokTuiResult> {
  try {
    await openLinux(buildLaunchCommand(cwd));
    return { ok: true };
  } catch (e) {
    return {
      ok: false,
      error: e instanceof Error ? e.message : String(e),
    };
  }
}
