// One row a link names, such as `#/storage?pool=hvx1/nas`. Rows carry
// `data-target="pool:hvx1/nas"`. The row is marked on every paint; it is
// scrolled to and focused only on the first paint after the link, so polls
// never move the page or the focus.

/** @param {string[]} params query names, first present wins */
export function linkTarget(params) {
  let key = null;
  let fresh = false;
  return {
    get key() {
      return key;
    },
    /** Reads the target from route params; no target clears the mark. */
    query(q) {
      const name = params.find((p) => q?.get(p));
      key = name ? `${name}:${q.get(name)}` : null;
      fresh = key !== null;
    },
    /**
     * Runs `draw`, then marks the target rows in `root`. Focus that sat on the
     * target before the redraw moves to its new row. Returns 'missing' when a
     * fresh link names no row.
     */
    paint(root, draw) {
      const was = document.activeElement;
      const held = key !== null && root.contains(was) && was.dataset?.target === key;
      draw();
      for (const el of root.querySelectorAll('.link-hit')) {
        if (el.dataset.target !== key) el.classList.remove('link-hit'), el.removeAttribute('aria-current');
      }
      if (key === null) return '';
      const rows = root.querySelectorAll(`[data-target="${CSS.escape(key)}"]`);
      for (const el of rows) {
        el.classList.add('link-hit');
        el.setAttribute('aria-current', 'true');
        el.tabIndex = -1;
      }
      const first = fresh;
      fresh = false;
      if (!rows.length) return first ? 'missing' : '';
      if (first) rows[0].scrollIntoView({ block: 'center' });
      if (first || held) rows[0].focus({ preventScroll: true });
      return '';
    },
  };
}
