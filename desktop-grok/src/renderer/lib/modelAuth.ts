import type { ModelState } from "../../electron/preload";

/** Modesty runs locally on Basalt — cloud OAuth login is never required. */
export function selectedModelNeedsGrokLogin(_models: ModelState): boolean {
  return false;
}
