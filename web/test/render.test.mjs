import test from 'node:test';
import assert from 'node:assert/strict';
import { duration } from '../js/dom.js';
import { parseMarkdown, parseInline, resolveHref } from '../js/markdown.js';
import { newNotePath, lockReason, noteCaret } from '../js/views/notes.js';
import { attention, attentionParts } from '../js/views/backups.js';
import { consent } from '../js/views/maintenance.js';

test('duration omits zero trailing units and keeps meaningful remainders', () => {
  assert.equal(duration(0), '0s');
  assert.equal(duration(7200), '2h');
  assert.equal(duration(7260), '2h 1m');
  assert.equal(duration(86400), '1d');
  assert.equal(duration(90000), '1d 1h');
});

test('markdown blocks', () => {
  const blocks = parseMarkdown('# Title\n\npara one\nline two\n- [x] done\n- todo\n\n```sh\nrm -rf <x>\n```\n> quote\n\n---');
  assert.deepEqual(
    blocks.map((b) => b.type),
    ['heading', 'para', 'list', 'code', 'quote', 'hr'],
  );
  assert.equal(blocks[2].items[0].checked, true);
  assert.equal(blocks[2].items[1].checked, null);
  assert.equal(blocks[3].text, 'rm -rf <x>');
});

test('inline html stays text', () => {
  assert.deepEqual(parseInline('<img src=x onerror=alert(1)>'), [{ type: 'text', text: '<img src=x onerror=alert(1)>' }]);
});

test('link targets are allow-listed', () => {
  assert.equal(resolveHref('javascript:alert(1)'), null);
  assert.equal(resolveHref('data:text/html,x'), null);
  assert.equal(resolveHref('//evil.example/x'), null);
  assert.equal(resolveHref('image.png'), null);
  assert.deepEqual(resolveHref('https://example.com'), { href: 'https://example.com', external: true });
  assert.deepEqual(resolveHref('../ops/disk.md#top', 'infra/hosts/nas.md'), { href: '#/notes?path=infra%2Fops%2Fdisk.md', external: false });
});

test('new note paths are relative markdown files', () => {
  assert.equal(newNotePath(' ops/disk '), 'ops/disk.md');
  assert.equal(newNotePath('/a/b.MD'), 'a/b.MD');
  for (const bad of ['', 'a/', '../x', 'a//b', 'a/./b']) assert.equal(newNotePath(bad), '', bad);
});

test('redacted or truncated notes are read-only', () => {
  assert.equal(lockReason({ redacted: false, truncated: false }), '');
  assert.match(lockReason({ redacted: true, truncated: false }), /redacted/);
  assert.match(lockReason({ redacted: false, truncated: true }), /too large/);
});

test('backup attention counts every alerted subject once', () => {
  const backups = {
    hosts: [
      { host: 'hvx1', failing: false, lastSuccess: new Date(1), outsideNativeJobs: [] },
      { host: 'hvx2', failing: false, lastSuccess: new Date(1), outsideNativeJobs: [101] },
    ],
    heartbeats: [{ id: 'notes', state: 'ok' }],
  };
  const alert = (subject, message) => ({ kind: 'backup', level: 'warning', subject, message });
  assert.equal(attention(backups), 1);
  const alerts = [
    alert('hvx1', 'last successful vzdump 48h ago'),
    alert('hvx2', '1 guests outside native Proxmox backup jobs'),
    alert('hvx3', 'vzdump state unknown: task list unavailable'),
    alert('notes', 'last backup report 30h ago'),
    alert('pg', 'expected backup never reported'),
  ];
  assert.deepEqual(attentionParts(backups, alerts), { outcome: 4, coverage: 1 });
});

test('cleanup consent names the listed sample and every file the plan moves', () => {
  const cleanup = (files, shown) => ({ kind: 'cleanup', files, sample: Array.from({ length: shown }, (_, i) => `cache/${i}`) });
  assert.equal(consent(cleanup(137, 100)), 'I reviewed the 100 shown and agree to quarantine all 137 files');
  assert.equal(consent(cleanup(3, 3)), 'I reviewed 3 files');
  assert.equal(consent(cleanup(1, 1)), 'I reviewed 1 file');
});

test('append positions count UTF-8 bytes before textarea newline normalization', () => {
  const body = 'λ🙂\r\nnext';
  assert.equal(noteCaret(body, '0'), 0);
  assert.equal(noteCaret(body, '6'), 3);
  assert.equal(noteCaret(body, '8'), 4);
  assert.equal(noteCaret(body, 'end'), 8);
  assert.equal(noteCaret(body, '200'), 8);
});
