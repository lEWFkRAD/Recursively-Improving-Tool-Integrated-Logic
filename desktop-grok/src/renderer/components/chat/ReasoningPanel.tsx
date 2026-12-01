import { useEffect, useMemo, useRef, useState } from "react";
import { HighlightText } from "./HighlightText";

/**
 * First-class Reasoning / Thinking panel for Modesty (Inkling-2-Mini / Basalt TIR).
 *
 * - Automatically expands while reasoning is actively streaming (`live`) so the user
 *   can watch Inkling's live chain-of-thought and TIR reasoning in a bounded,
 *   auto-scrolling field without double-clicking nested folds.
 * - Shows a compact preview line + estimated token count when collapsed, and stays
 *   one-click expandable for both live turns and replayed sessions loaded from SQLite.
 */
export function ReasoningPanel({
  text,
  live = false,
  searchHit = false,
  highlightQuery,
}: {
  text: string;
  live?: boolean;
  searchHit?: boolean;
  highlightQuery?: string | null;
}) {
  const userToggled = useRef(false);
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const [open, setOpen] = useState(() => Boolean(live || searchHit));

  useEffect(() => {
    if (searchHit) {
      setOpen(true);
      return;
    }
    if (live && !userToggled.current) {
      setOpen(true);
      return;
    }
    if (!live && !userToggled.current) {
      // Gently collapse once the assistant moves on to final output, unless the
      // user explicitly clicked it open/closed.
      setOpen(false);
    }
  }, [live, searchHit]);

  useEffect(() => {
    if (live && open && bodyRef.current) {
      bodyRef.current.scrollTop = bodyRef.current.scrollHeight;
    }
  }, [text, live, open]);

  const approxTokens = useMemo(
    () => Math.max(1, Math.round(text.trim().length / 4)),
    [text],
  );

  const previewLine = useMemo(() => {
    const firstNonEmpty = text
      .split(/\r?\n/)
      .map((l) => l.trim())
      .find((l) => l.length > 0);
    if (!firstNonEmpty) return "";
    return firstNonEmpty.length > 96
      ? `${firstNonEmpty.slice(0, 96)}…`
      : firstNonEmpty;
  }, [text]);

  if (!text.trim()) return null;

  return (
    <div
      className={`modesty-reasoning-panel${open ? " is-open" : ""}${live ? " is-live" : ""}`}
    >
      <button
        type="button"
        className="modesty-reasoning-header"
        aria-expanded={open}
        onClick={() => {
          userToggled.current = true;
          setOpen((v) => !v);
        }}
      >
        <span className="modesty-reasoning-chevron" aria-hidden="true">
          {open ? "▾" : "▸"}
        </span>
        <span className="modesty-reasoning-title">
          {live ? "Thinking" : "Reasoning"}
        </span>
        {live ? (
          <span className="working-dots compact" aria-hidden="true">
            <span />
            <span />
            <span />
          </span>
        ) : null}
        <span className="modesty-reasoning-meta">~{approxTokens} tok</span>
        {!open && previewLine ? (
          <span className="modesty-reasoning-preview">{previewLine}</span>
        ) : null}
      </button>
      {open ? (
        <div ref={bodyRef} className="modesty-reasoning-body">
          <div className="modesty-reasoning-text">
            <HighlightText text={text} query={highlightQuery} />
          </div>
        </div>
      ) : null}
    </div>
  );
}
