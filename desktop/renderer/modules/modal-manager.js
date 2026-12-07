/* Modesty Desktop — Shared Modal Manager (Zero-Build, Accessible)
 * - Centralized modal stack with Escape-to-close (LIFO), Tab focus trap, and focus restoration
 * - Ensures role="dialog" + aria-modal="true" on every managed modal
 * - Single source of truth for hasOpenModal() (used by drop-veil, Escape abort guard, Melange)
 */
(() => {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const FOCUSABLE_SEL = [
    'a[href]',
    'button:not([disabled])',
    'input:not([disabled]):not([type="hidden"])',
    'select:not([disabled])',
    'textarea:not([disabled])',
    '[tabindex]:not([tabindex="-1"])',
  ].join(', ');

  const stack = [];

  function isVisible(el) {
    if (!el || !el.isConnected) return false;
    if (el.classList.contains('hidden')) return false;
    const style = window.getComputedStyle(el);
    return style.display !== 'none' && style.visibility !== 'hidden';
  }

  function getFocusable(container) {
    return Array.from(container.querySelectorAll(FOCUSABLE_SEL)).filter((node) => {
      if (!isVisible(node)) return false;
      const rect = node.getBoundingClientRect();
      return rect.width > 0 || rect.height > 0;
    });
  }

  function pruneStale() {
    for (let i = stack.length - 1; i >= 0; i--) {
      const entry = stack[i];
      if (!entry.el || !entry.el.isConnected || entry.el.classList.contains('hidden')) {
        if (entry.el?.id === 'modesty-lightbox' && entry.el.classList.contains('open')) continue;
        stack.splice(i, 1);
      }
    }
  }

  function open(el, onClose, opts = {}) {
    if (!el) return;
    if (!el.getAttribute('role')) el.setAttribute('role', 'dialog');
    if (!el.getAttribute('aria-modal')) el.setAttribute('aria-modal', 'true');
    if (opts.label && !el.getAttribute('aria-label') && !el.getAttribute('aria-labelledby')) {
      el.setAttribute('aria-label', opts.label);
    }

    const existingIdx = stack.findIndex((item) => item.el === el);
    const prevFocus = existingIdx >= 0
      ? stack[existingIdx].prevFocus
      : (document.activeElement instanceof HTMLElement ? document.activeElement : null);

    if (existingIdx >= 0) stack.splice(existingIdx, 1);
    stack.push({ el, onClose: typeof onClose === 'function' ? onClose : null, prevFocus });

    if (opts.autoFocus !== false) {
      window.requestAnimationFrame(() => {
        if (!isVisible(el)) return;
        const active = document.activeElement;
        if (active && el.contains(active)) return;
        const target = (opts.initialFocus && el.querySelector(opts.initialFocus))
          || getFocusable(el)[0];
        if (target && typeof target.focus === 'function') {
          target.focus({ preventScroll: true });
        }
      });
    }
  }

  function close(el, opts = {}) {
    if (!el) return;
    const idx = stack.findIndex((item) => item.el === el);
    let prevFocus = null;
    if (idx >= 0) {
      prevFocus = stack[idx].prevFocus;
      stack.splice(idx, 1);
    }
    if (opts.restoreFocus !== false && prevFocus && prevFocus.isConnected) {
      window.requestAnimationFrame(() => {
        if (!hasOpenModal() && typeof prevFocus.focus === 'function') {
          prevFocus.focus({ preventScroll: true });
        }
      });
    }
  }

  function closeTop() {
    pruneStale();
    if (stack.length > 0) {
      const top = stack[stack.length - 1];
      if (top.onClose) {
        top.onClose();
      } else {
        top.el.classList.add('hidden');
        top.el.classList.remove('open');
        close(top.el);
      }
      return true;
    }
    // Fallback for any unmanaged modal backdrop still visible in DOM
    const openBackdrop = document.querySelector(
      '.nocturne-modal-backdrop:not(.hidden), #omnibox-backdrop:not(.hidden), #modesty-lightbox.open'
    );
    if (openBackdrop) {
      openBackdrop.classList.add('hidden');
      openBackdrop.classList.remove('open');
      return true;
    }
    return false;
  }

  function hasOpenModal() {
    pruneStale();
    if (stack.length > 0) return true;
    return Boolean(document.querySelector(
      '.nocturne-modal-backdrop:not(.hidden), #omnibox-backdrop:not(.hidden), #modesty-lightbox.open'
    ));
  }

  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      if (e.defaultPrevented) return;
      pruneStale();
      if (stack.length > 0) {
        e.preventDefault();
        e.stopImmediatePropagation();
        closeTop();
      }
      return;
    }

    if (e.key === 'Tab') {
      pruneStale();
      if (stack.length === 0) return;
      const top = stack[stack.length - 1];
      const focusable = getFocusable(top.el);
      if (focusable.length === 0) {
        e.preventDefault();
        return;
      }
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const active = document.activeElement;
      if (e.shiftKey) {
        if (!top.el.contains(active) || active === first) {
          e.preventDefault();
          last.focus();
        }
      } else {
        if (!top.el.contains(active) || active === last) {
          e.preventDefault();
          first.focus();
        }
      }
    }
  }, true);

  window.StudioModules.ModalManager = {
    open,
    close,
    closeTop,
    hasOpenModal,
  };
})();
