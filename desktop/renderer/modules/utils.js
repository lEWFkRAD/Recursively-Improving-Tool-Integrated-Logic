'use strict';
(() => {
  const HTML_MAP = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
  function escHtml(s) {
    return String(s ?? '').replace(/[&<>"']/g, (c) => HTML_MAP[c]);
  }
  const $ = (sel, root = document) => (root || document).querySelector(sel);
  const $$ = (sel, root = document) => Array.from((root || document).querySelectorAll(sel));

  function createApiFetch({ getBase, getToken, getHeaders } = {}) {
    return function apiFetch(path, opts = {}) {
      const base = String((typeof getBase === 'function' ? getBase() : '') || '').replace(/\/+$/, '');
      const url = /^https?:\/\//i.test(path) ? path : `${base}${path}`;
      const headers = new Headers(opts.headers || {});
      const token = typeof getToken === 'function' ? getToken() : '';
      if (token && !headers.has('Authorization')) {
        headers.set('Authorization', `Bearer ${token}`);
      }
      if (typeof getHeaders === 'function') {
        const extra = getHeaders(path, opts) || {};
        for (const [k, v] of Object.entries(extra)) {
          if (v != null && !headers.has(k)) headers.set(k, String(v));
        }
      }
      return fetch(url, { ...opts, headers });
    };
  }

  async function fetchJson(apiFetchFn, path, opts = {}) {
    const res = await apiFetchFn(path, opts);
    const data = await res.json().catch(() => null);
    return { ok: res.ok, status: res.status, data, res };
  }

  window.ModestyUtils = {
    escHtml,
    escapeHtml: escHtml,
    $,
    $$,
    createApiFetch,
    fetchJson,
  };
})();
