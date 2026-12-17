// Runs in the superlab isolated world of every document. Resolves the cursor under the pointer
// like Blink and reports it through the world's binding only when it changes. It reads layout and
// computed style, never changes the page, and listens passively.
(() => {
    if (globalThis.superlabCursorObserved) return;
    globalThis.superlabCursorObserved = true;
    // A browser-owned sheet takes focus from the document. Ignore synthetic
    // events and changes between fields or frames inside the page.
    if (self === top) {
        const focus = e => {
            if (e.isTrusted && e.target === window)
                globalThis.superlabCursor?.(document.hasFocus() ? 'window-focus' : 'window-blur');
        };
        addEventListener('blur', focus);
        addEventListener('focus', focus);
    }
    const TEXT = new Set(['text', 'search', 'url', 'tel', 'email', 'password', 'number',
        'date', 'datetime-local', 'month', 'time', 'week']);
    let last = '', x = 0, y = 0, inside = false, selecting = false, scheduled = false;

    // The binding arrives after the document starts. Until then nothing counts as reported.
    const report = cursor => {
        const binding = globalThis.superlabCursor;
        if (binding && cursor !== last) {
            last = cursor;
            binding(cursor);
        }
    };

    // The deepest element at the point, through open shadow roots.
    const at = () => {
        let root = document, element = null;
        const roots = [];
        for (;;) {
            const next = root.elementFromPoint(x, y);
            if (!next || next === element) return [element, roots];
            element = next;
            if (!element.shadowRoot) return [element, roots];
            root = element.shadowRoot;
            roots.push(root);
        }
    };

    const editable = e => e.isContentEditable
        || ((e.tagName === 'TEXTAREA' || (e.tagName === 'INPUT' && TEXT.has(e.type))) && !e.disabled);

    // Blink shows the I-beam over text where a selection can start: not under user-select: none or in a link.
    // The caret position is the nearest text, so it counts only in the element under the pointer.
    const overText = (element, roots) => {
        const caret = document.caretPositionFromPoint
            ? document.caretPositionFromPoint(x, y, { shadowRoots: roots })
            : document.caretRangeFromPoint?.(x, y);
        const node = caret?.offsetNode ?? caret?.startContainer;
        if (node?.nodeType !== Node.TEXT_NODE || node.parentElement !== element || !node.data.trim()) return false;
        const offset = caret.offset ?? caret.startOffset;
        const range = document.createRange();
        range.setStart(node, Math.max(0, offset - 1));
        range.setEnd(node, Math.min(node.length, offset + 1));
        if (![...range.getClientRects()].some(r => x >= r.left && x < r.right && y >= r.top && y < r.bottom)) {
            return false;
        }
        const style = getComputedStyle(element);
        return (style.userSelect || style.webkitUserSelect) !== 'none' && !element.closest('a[href]');
    };

    const resolve = () => {
        const root = document.documentElement;
        // The viewport's scrollbars use the arrow.
        if (!root || x >= root.clientWidth || y >= root.clientHeight) return 'default';
        if (selecting) return 'text';
        const [element, roots] = at();
        if (!element) return 'default';
        const cursor = getComputedStyle(element).cursor;
        // An image list ends with the keyword used when no image loads.
        const keyword = cursor.slice(cursor.lastIndexOf(',') + 1).trim().replace(/^-webkit-/, '');
        if (keyword !== 'auto') return keyword;
        return editable(element) || overText(element, roots) ? 'text' : 'default';
    };

    const update = () => {
        if (!inside) return;
        try {
            report(resolve());
        } catch {}
    };

    // Scrolling and clicks change what is under a still pointer. Check once per frame.
    const later = () => {
        if (!scheduled) {
            scheduled = true;
            requestAnimationFrame(() => {
                scheduled = false;
                update();
            });
        }
    };

    const options = { capture: true, passive: true };
    addEventListener('pointermove', e => {
        x = e.clientX;
        y = e.clientY;
        inside = true;
        update();
    }, options);
    addEventListener('pointerdown', e => {
        x = e.clientX;
        y = e.clientY;
        inside = true;
        // A selection drag keeps the I-beam wherever it goes, as in Blink.
        selecting = e.button === 0 && last === 'text';
        later();
    }, options);
    addEventListener('pointerup', () => {
        selecting = false;
        later();
    }, options);
    // Leaving the document or entering a child frame: the other side reports its own cursor.
    addEventListener('pointerout', e => {
        const to = e.relatedTarget;
        if (!to || to.tagName === 'IFRAME' || to.tagName === 'FRAME') {
            inside = false;
            try {
                report('default');
            } catch {}
            last = '';
        }
    }, options);
    addEventListener('scroll', later, options);
    addEventListener('wheel', later, options);
})();
