// Only top-level Browser documents. Let Chromium enforce image policy and
// rasterize ICO/SVG/etc. The host only receives a fixed-size RGBA thumbnail.
(() => {
    if (self !== top || !/^https?:$/.test(location.protocol) || globalThis.superlabSidebar) return;
    globalThis.superlabSidebar = true;
    let playing = false;
    const media = () => {
        const active = [...document.querySelectorAll('audio,video')].some(
            m => !m.paused && !m.ended && !m.muted && m.volume > 0 && m.readyState >= 2);
        if (active !== playing && globalThis.superlabCursor) {
            playing = active;
            superlabCursor(playing ? 'media:on' : 'media:off');
        }
    };
    for (const event of ['playing', 'pause', 'ended', 'volumechange', 'emptied'])
        addEventListener(event, media, true);

    let last, timer;
    const update = async () => {
        media();
        const icons = [...document.querySelectorAll('link[rel~="icon" i][href]')].reverse()
            .filter(l => !l.media || matchMedia(l.media).matches).map(l => l.href)
            .filter(url => /^(https?:|data:image\/)/i.test(url));
        const fallback = location.origin + '/favicon.ico';
        const src = icons[0] || fallback;
        if (last === src) return;
        last = src;
        for (const url of new Set([...icons.slice(0, 2), fallback])) {
            if (last !== src) return;
            const image = new Image();
            image.crossOrigin = 'anonymous';
            image.referrerPolicy = 'no-referrer';
            image.src = url;
            try {
                await image.decode();
                if (last !== src) return;
                const ctx = new OffscreenCanvas(24, 24).getContext('2d');
                ctx.drawImage(image, 0, 0, 24, 24);
                const data = ctx.getImageData(0, 0, 24, 24).data;
                globalThis.superlabCursor?.('icon:' + btoa(String.fromCharCode(...data)));
                return;
            } catch {} // Try the next candidate if unavailable or blocked by image policy.
        }
    };
    const start = () => {
        if (document.head) new MutationObserver(() => {
            clearTimeout(timer);
            timer = setTimeout(update, 250);
        }).observe(document.head, {childList: true, subtree: true, attributeFilter: ['rel', 'href']});
        setTimeout(update, 60);
    };
    if (document.readyState === 'loading') addEventListener('DOMContentLoaded', start, {once: true});
    else start();
})();
