import test from 'node:test';
import assert from 'node:assert/strict';
import { sidebarLayout } from '../js/visuals.js';

test("the sidebar keeps the operator's fold choice on every view, T3 included", () => {
  for (const view of ['fleet', 'jobs', 'browser', 'code', 'settings']) {
    assert.equal(sidebarLayout({ fold: true, view }).folded, true, view);
    assert.equal(sidebarLayout({ fold: false, view, width: 900 }).folded, false, view);
  }
  assert.equal(sidebarLayout({ fold: null, width: 1440 }).folded, false, 'wide windows start expanded');
  assert.equal(sidebarLayout({ fold: null, width: 1000 }).folded, true, 'narrow windows start folded');
  assert.equal(sidebarLayout({ fold: true, phone: true }).folded, false, 'the phone drawer never folds');
});

test('tabs follow the setting, and Browser always lists them', () => {
  assert.equal(sidebarLayout({ showTabs: false, view: 'fleet' }).tabs, false);
  assert.equal(sidebarLayout({ showTabs: false, view: 'code' }).tabs, false);
  assert.equal(sidebarLayout({ showTabs: false, view: 'browser' }).tabs, true);
  assert.equal(sidebarLayout({ showTabs: true, view: 'code' }).tabs, true);
});
