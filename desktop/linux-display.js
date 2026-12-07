'use strict';
// Linux display startup policy (Ozone platform) shared by main.js and widget-main.js.

const fs = require('fs');
const path = require('path');

const NVIDIA_VENDOR_ID = '0x10de';
const NVIDIA_DRIVER = 'nvidia';
const OZONE_PLATFORMS = new Set(['x11', 'wayland']);

// True only when we can positively confirm every DRM card is an NVIDIA GPU
// bound to the proprietary `nvidia` driver. Linux only.
//  - Any unreadable vendor/driver entry means "unknown" and gives false, so
//    callers keep their default behaviour instead of applying the workaround
//    on a machine we could not classify (e.g. a possible hybrid setup).
//  - The vendor id is 0x10de whichever driver is bound, so the bound driver is
//    checked too: nouveau goes through Mesa, not the proprietary stack.
function isPureNvidia({ platform = process.platform, drmBase = '/sys/class/drm' } = {}) {
  if (platform !== 'linux') return false;
  try {
    const cards = fs.readdirSync(drmBase).filter((d) => d.startsWith('card') && !d.includes('-'));
    if (cards.length === 0) return false;
    return cards.every((card) => {
      const dev = path.join(drmBase, card, 'device');
      const vendor = fs.readFileSync(path.join(dev, 'vendor'), 'utf8').trim().toLowerCase();
      const driver = path.basename(fs.readlinkSync(path.join(dev, 'driver')));
      return vendor === NVIDIA_VENDOR_ID && driver === NVIDIA_DRIVER;
    });
  } catch { return false; }
}

// Ozone platform to pass to Chromium, or null to leave Chromium's default.
//  - MODESTY_OZONE=x11|wayland overrides everything (invalid values ignored).
//  - Wayland session: native Wayland, except pure-NVIDIA -> XWayland. Native
//    Wayland builds the DOM but never presents the surface under KWin on NVIDIA
//    (blank window; Arch, RTX 3060, Electron 35). Elsewhere native Wayland avoids
//    the pinned CPU core XWayland costs (Omarchy/Hyprland, 2026-12-04).
function pickOzonePlatform({ env = process.env, platform = process.platform, pureNvidia } = {}) {
  if (platform !== 'linux') return null;
  const forced = env.MODESTY_OZONE;
  if (forced && OZONE_PLATFORMS.has(forced)) return forced;
  if (!env.WAYLAND_DISPLAY) return null;
  return (pureNvidia ?? isPureNvidia({ platform })) ? 'x11' : 'wayland';
}

module.exports = { isPureNvidia, pickOzonePlatform };
