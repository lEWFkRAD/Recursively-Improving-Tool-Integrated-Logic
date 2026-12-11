'use strict';
(() => {
  const LS_STYLE = 'modesty_spiral_style', LS_PALETTE = 'modesty_spiral_palette';
  const STYLES = new Set(['silk', 'crystal', 'lumen', 'off']);
  const PALETTES = new Set(['lagoon', 'moonstone', 'gilded']);
  let style = STYLES.has(localStorage.getItem(LS_STYLE)) ? localStorage.getItem(LS_STYLE) : 'silk';
  let palette = PALETTES.has(localStorage.getItem(LS_PALETTE)) ? localStorage.getItem(LS_PALETTE) : 'lagoon';
  const makeSvg = (sz) =>
    `<svg class="spiral-svg" viewBox="0 0 36 36" width="${sz}" height="${sz}" aria-hidden="true">` +
    `<circle class="spiral-track" cx="18" cy="18" r="13" fill="none" stroke-width="2.2"/>` +
    `<path class="spiral-arc" d="M18 5a13 13 0 0 1 11.2 6.5" fill="none" stroke-width="2.6" stroke-linecap="round"/></svg>`;
  const syncDom = () => {
    document.body?.setAttribute('data-spiral-style', style);
    document.body?.setAttribute('data-spiral-palette', palette);
  };
  const setStyle = (v) => { if (STYLES.has(v)) { style = v; try { localStorage.setItem(LS_STYLE, v); } catch {} syncDom(); } };
  const setPalette = (v) => { if (PALETTES.has(v)) { palette = v; try { localStorage.setItem(LS_PALETTE, v); } catch {} syncDom(); } };
  const pulse = () => {
    document.body?.classList.remove('spiral-pulse');
    void document.body?.offsetWidth;
    document.body?.classList.add('spiral-pulse');
  };
  function init() {
    syncDom();
    [['spiral-empty-vessel', 56], ['spiral-topbar-orb', 22]].forEach(([id, sz]) => {
      const btn = document.getElementById(id);
      if (!btn) return;
      btn.innerHTML = makeSvg(sz);
      btn.addEventListener('click', pulse);
    });
    const sSel = document.getElementById('set-spiral-style');
    if (sSel) { sSel.value = style; sSel.addEventListener('change', () => setStyle(sSel.value)); }
    const pSel = document.getElementById('set-spiral-palette');
    if (pSel) { pSel.value = palette; pSel.addEventListener('change', () => setPalette(pSel.value)); }
  }
  window.StudioModules = window.StudioModules || {};
  window.StudioModules.SpiralIdleIcon = { pulse, setStyle, setPalette, getState: () => ({ style, palette }) };
  document.readyState === 'loading' ? document.addEventListener('DOMContentLoaded', init, { once: true }) : init();
})();
