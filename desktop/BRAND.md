# Modesty Desktop — Variation 6 Brand

Applied 2026-12-04 from Jeff's Variation 6 "Modular Rack & Circuit Grid"
brand (assets: `~/workspace/modesty-brand/variation-6/`).

## Palette (from the brand sheet)

| Token | Swatch | Hex |
|---|---|---|
| Charcoal N-01 | base / panels | `#26262A` / `#1B1B1F` / `#2E2E33` |
| Steel Gray S-02 | muted metal | `#82868B` |
| Off-White W-03 | text | `#E9E6DD` |
| Coral Orange C-04 | primary accent | `#FF6556` |
| LED Teal T-05 | secondary accent | `#3FBDB6` |

Implemented as the **Rack** theme in `renderer/styles.css` (the default for
fresh installs; existing users keep their saved theme) plus `--brand-*`
tokens in `:root`.

## Icons

Hyper-realistic CNC hardware emblem icons (red tactile button + amber LED +
sapphire cyan side meter, 3 Torx screws) ship in paired Light & Dark editions:

- **Light Mode:** Raw Aerospace Titanium (`icon-light.png`, `icon-light.icns`,
  `icon-light.ico`, `renderer/assets/app-icon-light-256.png`, iOS `AppIcon-1024.png`,
  Android default `mipmap-*`).
- **Dark Mode:** Stealth Obsidian DLC (`icon-dark.png`, `icon-dark.icns`,
  `icon-dark.ico`, `renderer/assets/app-icon-dark-256.png`, iOS `AppIcon-Dark-1024.png`,
  watchOS `AppIcon-1024.png`, Android `mipmap-night-*`).
- Default fallbacks (`icon.png`, `icon.ico`, `icon.icns`, `renderer/assets/app-icon-256.png`)
  match the Dark Mode Stealth Obsidian DLC master; `main.js` and `widget-main.js`
  swap window/dock/tray icons live via `nativeTheme`, and the renderer/widget swap
  sidebar brand icons by active light/dark theme.

## Wordmark

`renderer/assets/wordmark-light-on-transparent.png` (dark surfaces) and
`wordmark-dark-on-transparent.png` (light surfaces) show in the chat
empty state, swapped by theme. The sidebar header uses the V6 icon art
(`renderer/assets/app-icon-256.png`) next to the "Modesty" name.

## Font — stand-in

The brand sheet's typeface is a generated specimen, not a real font.
**Chakra Petch** (Medium/SemiBold/Bold, `renderer/assets/fonts/`) is the
stand-in: bold geometric sans with squared, angular cuts — the closest
freely licensed match among Chakra Petch / Michroma / Orbitron / Audiowide
(Michroma is single-weight and far wider; Orbitron is rounder and more
sci-fi; Audiowide is curved). License: SIL Open Font License 1.1
(`renderer/assets/fonts/OFL.txt`). Applied via `--font-display` to the
brand name, headings, topbar title, and theme-card names. Replace with the
custom-cut brand font when one exists.
