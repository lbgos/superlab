import test from 'node:test';
import assert from 'node:assert/strict';
import { backupAlerts, backupIssues } from '../js/views/backups.js';

test('backup warnings lead to the exact host or reporter, including absent reports', () => {
  const id = 'node & copy';
  const backups = {
    hosts: [{ host: id, lastSuccess: new Date(1), outsideNativeJobs: [11] }, { host: 'failed', failing: true }],
    heartbeats: [{ id, state: 'ok' }],
  };
  const alerts = backupAlerts([
    { kind: 'backup', subject: id, message: '1 guests outside native Proxmox backup jobs' },
    { kind: 'backup', subject: id, message: 'late report' },
    { kind: 'backup', subject: 'missing', message: 'never reported' },
    { kind: 'backup', subject: 'unread', message: 'vzdump state unknown' },
  ]);
  const issues = backupIssues(backups, alerts);
  assert.equal(issues[0].critical, true);
  assert.deepEqual(issues.map(({ href }) => href), [
    '#/backups?host=failed',
    '#/backups?host=node+%26+copy',
    '#/backups?host=unread',
    '#/backups?reporter=node+%26+copy',
    '#/backups?reporter=missing',
  ]);
});
