import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { isPureNvidia, pickOzonePlatform } = require('../linux-display.js');

// cards: [{ vendor, driver }]; omit a field to simulate an unreadable entry.
function fakeDrm(cards) {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'drm-'));
  cards.forEach(({ vendor, driver }, i) => {
    const dev = path.join(base, `card${i}`, 'device');
    fs.mkdirSync(dev, { recursive: true });
    if (vendor !== undefined) fs.writeFileSync(path.join(dev, 'vendor'), `${vendor}\n`);
    if (driver !== undefined) fs.symlinkSync(`../../../../bus/pci/drivers/${driver}`, path.join(dev, 'driver'));
  });
  fs.mkdirSync(path.join(base, 'card0-HDMI-A-1')); // connector entry, must be ignored
  return base;
}
const NV = { vendor: '0x10de', driver: 'nvidia' };
const detect = (cards) => isPureNvidia({ platform: 'linux', drmBase: fakeDrm(cards) });

test('isPureNvidia: only when every card is NVIDIA on the nvidia driver', () => {
  assert.equal(detect([NV]), true);
  assert.equal(detect([{ vendor: '0x10DE', driver: 'nvidia' }]), true); // case-insensitive
  assert.equal(detect([NV, { vendor: '0x8086', driver: 'i915' }]), false); // hybrid
  assert.equal(detect([{ vendor: '0x10de', driver: 'nouveau' }]), false); // Mesa path
  assert.equal(detect([]), false);
  assert.equal(isPureNvidia({ platform: 'linux', drmBase: '/nonexistent' }), false);
  assert.equal(isPureNvidia({ platform: 'darwin', drmBase: fakeDrm([NV]) }), false);
});

test('isPureNvidia: unreadable card info is unknown, not ignored', () => {
  assert.equal(detect([NV, { driver: 'i915' }]), false); // other card's vendor unreadable
  assert.equal(detect([NV, { vendor: '0x8086' }]), false); // other card's driver unreadable
  assert.equal(detect([{ vendor: '0x10de' }]), false); // driver symlink missing
});

test('pickOzonePlatform: policy', () => {
  const wl = { WAYLAND_DISPLAY: 'wayland-1' };
  assert.equal(pickOzonePlatform({ env: wl, platform: 'linux', pureNvidia: true }), 'x11');
  assert.equal(pickOzonePlatform({ env: wl, platform: 'linux', pureNvidia: false }), 'wayland');
  assert.equal(pickOzonePlatform({ env: {}, platform: 'linux', pureNvidia: true }), null);
  assert.equal(pickOzonePlatform({ env: wl, platform: 'win32', pureNvidia: true }), null);
  assert.equal(pickOzonePlatform({ env: { ...wl, MODESTY_OZONE: 'wayland' }, platform: 'linux', pureNvidia: true }), 'wayland');
  assert.equal(pickOzonePlatform({ env: { ...wl, MODESTY_OZONE: 'bogus' }, platform: 'linux', pureNvidia: true }), 'x11');
});
