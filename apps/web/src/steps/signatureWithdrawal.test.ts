import { expect, test } from 'bun:test';
import { rolesToWithdraw } from './signatureWithdrawal';

const own = { authority_id: 'emp-approver', role: 'approver', shape_hash: 'current' };
const step = {
  status: 'active',
  sign_off_shape: 'current',
  sign_offs: [
    own,
    { ...own },
    { ...own, authority_id: 'emp-colleague', role: 'reviewer' },
    { ...own, shape_hash: 'previous', role: 'witness' },
    { ...own, voided_at: '2026-11-30T00:00:00Z', role: 'owner' },
  ],
};

test('only the current viewer’s live roles are offered for withdrawal', () => {
  expect(rolesToWithdraw(step, 'emp-approver')).toEqual(['approver']);
  expect(rolesToWithdraw(step, 'emp-colleague')).toEqual(['reviewer']);
  expect(rolesToWithdraw(step, 'emp-admin')).toEqual([]);
  expect(rolesToWithdraw(step, null)).toEqual([]);
  expect(rolesToWithdraw({ ...step, sign_offs: [{ ...own, authority_id: 'agent-test' }] }, 'agent-test')).toEqual([]);
});

test('finished steps and a missing current shape suppress withdrawal', () => {
  for (const status of ['completed', 'skipped']) {
    expect(rolesToWithdraw({ ...step, status }, 'emp-approver')).toEqual([]);
  }
  expect(rolesToWithdraw({ ...step, sign_off_shape: undefined }, 'emp-approver')).toEqual([]);
});
