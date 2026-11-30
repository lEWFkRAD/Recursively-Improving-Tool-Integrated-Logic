import { accessSync, constants } from "node:fs";
import path from "node:path";
import { app } from "electron";

export const GROK_BUILD_ARTIFACT_VERSION = "modesty-0.2.0";

function isExecutable(filePath: string): boolean {
  try {
    accessSync(filePath, process.platform === "win32" ? undefined : constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

function modestyBridgeCandidate(): string {
  if (app.isPackaged) {
    return path.join(process.resourcesPath, "scripts", "modesty-acp.mjs");
  }
  return path.join(app.getAppPath(), "scripts", "modesty-acp.mjs");
}

export type GrokProbe = {
  path: string;
  version: string | null;
};

/** Locate the local Modesty ACP stdio bridge executable. */
export function findGrok(): GrokProbe | null {
  const candidate = modestyBridgeCandidate();
  if (!isExecutable(candidate)) return null;
  return {
    path: candidate,
    version: "modesty 0.2.0 (Basalt TIR v4)",
  };
}
