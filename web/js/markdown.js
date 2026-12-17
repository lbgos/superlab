// Small Markdown subset parsed to a plain tree, then rendered with DOM nodes.
// No HTML passthrough: raw tags in notes render as text.

export function parseMarkdown(src) {
  const lines = String(src).replace(/\r\n?/g, '\n').split('\n');
  const blocks = [];
  let i = 0;
  const isBlank = (l) => /^\s*$/.test(l);
  const starts = (l) => /^(#{1,6}\s|```|>|\s*([-*+]|\d+[.)])\s|\s*(-{3,}|\*{3,}|_{3,})\s*$)/.test(l);

  while (i < lines.length) {
    const line = lines[i];
    if (isBlank(line)) {
      i++;
      continue;
    }
    let m;
    if ((m = /^```\s*(\S*)/.exec(line))) {
      const body = [];
      i++;
      while (i < lines.length && !/^```\s*$/.test(lines[i])) body.push(lines[i++]);
      i++;
      blocks.push({ type: 'code', lang: m[1], text: body.join('\n') });
    } else if ((m = /^(#{1,6})\s+(.*?)\s*#*\s*$/.exec(line))) {
      blocks.push({ type: 'heading', level: m[1].length, inline: parseInline(m[2]) });
      i++;
    } else if (/^\s*(-{3,}|\*{3,}|_{3,})\s*$/.test(line)) {
      blocks.push({ type: 'hr' });
      i++;
    } else if (/^>/.test(line)) {
      const body = [];
      while (i < lines.length && /^>/.test(lines[i])) body.push(lines[i++].replace(/^>\s?/, ''));
      blocks.push({ type: 'quote', children: parseMarkdown(body.join('\n')) });
    } else if ((m = /^\s*([-*+]|\d+[.)])\s/.exec(line))) {
      const ordered = /\d/.test(m[1]);
      const items = [];
      while (i < lines.length && (m = /^\s*([-*+]|\d+[.)])\s+(.*)$/.exec(lines[i])) && /\d/.test(m[1]) === ordered) {
        const task = /^\[([ xX])\]\s+(.*)$/.exec(m[2]);
        items.push(task ? { checked: task[1] !== ' ', inline: parseInline(task[2]) } : { checked: null, inline: parseInline(m[2]) });
        i++;
      }
      blocks.push({ type: 'list', ordered, items });
    } else {
      const body = [];
      while (i < lines.length && !isBlank(lines[i]) && !(body.length && starts(lines[i]))) body.push(lines[i++].trim());
      blocks.push({ type: 'para', inline: parseInline(body.join(' ')) });
    }
  }
  return blocks;
}

const INLINE = /(`+)([^`]|[^`][\s\S]*?[^`])\1(?!`)|\*\*([^*]+)\*\*|__([^_]+)__|\*([^*\s][^*]*)\*|_([^_\s][^_]*)_|\[([^\]]+)\]\(([^)\s]+)\)/;

export function parseInline(text) {
  const out = [];
  let rest = text;
  let m;
  while ((m = INLINE.exec(rest))) {
    if (m.index) out.push({ type: 'text', text: rest.slice(0, m.index) });
    if (m[1]) out.push({ type: 'code', text: m[2] });
    else if (m[3] ?? m[4]) out.push({ type: 'strong', children: parseInline(m[3] ?? m[4]) });
    else if (m[5] ?? m[6]) out.push({ type: 'em', children: parseInline(m[5] ?? m[6]) });
    else out.push({ type: 'link', href: m[8], children: parseInline(m[7]) });
    rest = rest.slice(m.index + m[0].length);
  }
  if (rest) out.push({ type: 'text', text: rest });
  return out;
}

/**
 * Maps a Markdown href to something safe to put in the DOM.
 * External http(s)/mailto stay; relative `.md` links open in the notes editor.
 */
export function resolveHref(href, notePath = '') {
  if (/^(https?:|mailto:)/i.test(href)) return { href, external: true };
  if (/^[a-z][a-z0-9+.-]*:/i.test(href) || href.startsWith('//')) return null;
  if (href.startsWith('#')) return { href, external: false };
  const [file] = href.split('#');
  if (!/\.md$/i.test(file)) return null;
  const base = file.startsWith('/') ? [] : notePath.split('/').slice(0, -1);
  for (const part of file.split('/')) {
    if (part === '..') base.pop();
    else if (part && part !== '.') base.push(part);
  }
  return { href: `#/notes?path=${encodeURIComponent(base.join('/'))}`, external: false };
}

export function renderMarkdown(src, { h, notePath = '' }) {
  const inline = (nodes) =>
    nodes.map((n) => {
      if (n.type === 'text') return n.text;
      if (n.type === 'code') return h('code', {}, n.text);
      if (n.type === 'strong') return h('strong', {}, inline(n.children));
      if (n.type === 'em') return h('em', {}, inline(n.children));
      const link = resolveHref(n.href, notePath);
      if (!link) return inline(n.children);
      return h('a', { href: link.href, target: link.external ? '_blank' : undefined, rel: link.external ? 'noopener noreferrer' : undefined }, inline(n.children));
    });
  const block = (b) => {
    switch (b.type) {
      case 'heading':
        return h(`h${b.level}`, {}, inline(b.inline));
      case 'para':
        return h('p', {}, inline(b.inline));
      case 'code':
        return h('pre', {}, h('code', { 'data-lang': b.lang || undefined }, b.text));
      case 'hr':
        return h('hr');
      case 'quote':
        return h('blockquote', {}, b.children.map(block));
      case 'list':
        return h(
          b.ordered ? 'ol' : 'ul',
          {},
          b.items.map((it) =>
            h('li', { class: it.checked === null ? undefined : 'task' }, it.checked === null ? null : h('input', { type: 'checkbox', checked: it.checked, disabled: true }), inline(it.inline)),
          ),
        );
      default:
        return null;
    }
  };
  return parseMarkdown(src).map(block);
}
