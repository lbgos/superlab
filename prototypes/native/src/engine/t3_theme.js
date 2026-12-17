(origin, theme) => {
    if (self !== top || self.origin !== origin) return;
    const library = 't3code:themes:v1';
    const halves = 't3code:theme-halves:v1';
    try {
        const raw = localStorage.getItem(library);
        const selection = localStorage.getItem(halves);
        const themes = JSON.parse(raw ?? '[]');
        if (!Array.isArray(themes)) return;
        const own = themes.filter(entry => entry?.id === theme.id);
        if (own.length === 0) {
            // Only seed an untouched selection. T3 clears the halves when
            // the user picks another theme. Never restore them on update.
            if (localStorage.getItem('t3code:theme') !== null || selection !== null) return;
            themes.push(theme);
        } else {
            const [previous] = own;
            if (own.length !== 1 || previous.managed !== true || previous.label !== theme.label || previous.css) return;
            themes[themes.indexOf(previous)] = theme;
        }
        const next = JSON.stringify(themes);
        if (next === raw) return;
        const restore = () => {
            if (raw === null) localStorage.removeItem(library);
            else localStorage.setItem(library, raw);
            if (selection === null) localStorage.removeItem(halves);
            else localStorage.setItem(halves, selection);
        };
        localStorage.setItem(library, next);
        if (!own.length) {
            try {
                localStorage.setItem(halves, JSON.stringify({light: theme.id, dark: theme.id}));
            } catch {
                restore();
                return;
            }
        }
        // A same-window write doesn't fire storage. T3 invalidates its palette cache, rereads
        // both keys and applies the selection in this listener, once its page has registered it.
        const notify = () => dispatchEvent(new StorageEvent('storage', {key: library, storageArea: localStorage}));
        const selected = () => {
            try {
                const mix = JSON.parse(localStorage.getItem(halves));
                return mix?.light === theme.id && mix?.dark === theme.id;
            } catch {
                return false;
            }
        };
        // T3 marks the library theme it shows on <html data-theme-id>. A T3 that does not show
        // a selected palette within 10 s does not read this format: leave it its own appearance.
        let tries = 0;
        const check = () => {
            if (!selected() || document.documentElement.dataset.themeId === theme.id) return;
            if (tries++ < 40) {
                setTimeout(() => { notify(); check(); }, 250);
            } else if (localStorage.getItem(library) === next) {
                restore();
                notify();
            }
        };
        notify();
        check();
    } catch {
        // Unavailable or malformed storage leaves T3 in charge of appearance.
    }
}
