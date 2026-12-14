import { makeClock as clock, NOON, deferred, until } from './helpers.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { DailyGate } from '../lib/daily.js';
import { DeadlineExceeded } from '../lib/deadline.js';

const noDeadline = new AbortController().signal;
const created = async () => ({ ok: true });

test('creates while the count is under the cap, refuses at the cap', async () => {
  const gate = new DailyGate({ cap: 3, now: clock() });
  const yes = await gate.run({ count: async () => 2, create: created }, noDeadline);
  assert.deepEqual(yes, { ok: true, counted: 2, created: { ok: true } });
  let createdAgain = false;
  const no = await gate.run({ count: async () => 3, create: async () => (createdAgain = true) }, noDeadline);
  assert.equal(no.ok, false);
  assert.equal(createdAgain, false);
});

test('Retry-After on a full day is the time to the next UTC day', async () => {
  for (const [at, expected] of [
    [Date.UTC(2026, 0, 1, 23, 59, 30), 30],
    [Date.UTC(2026, 0, 1, 0, 0, 0), 86400],
    [NOON, 43200],
  ]) {
    const gate = new DailyGate({ cap: 1, now: clock(at) });
    assert.equal((await gate.run({ count: async () => 1, create: created }, noDeadline)).retryAfter, expected);
  }
});

test('the count is asked for the day the turn started in, with the cap', async () => {
  const gate = new DailyGate({ cap: 7, now: clock(Date.UTC(2026, 11, 14, 23, 59, 59)) });
  const asked = [];
  await gate.run({ count: async (day, cap) => (asked.push([day, cap]), 0), create: created }, noDeadline);
  assert.deepEqual(asked, [[Date.UTC(2026, 11, 14), 7]]);
});

test('a confirmed creation raises the floor for that day only', async () => {
  const now = clock();
  const gate = new DailyGate({ cap: 5, now });
  await gate.run({ count: async () => 4, create: created }, noDeadline);
  // GitHub still says 4, but the instance knows of 5.
  assert.equal((await gate.run({ count: async () => 4, create: created }, noDeadline)).ok, false);
  now.set(NOON + 24 * 60 * 60 * 1000);
  assert.equal((await gate.run({ count: async () => 0, create: created }, noDeadline)).ok, true);
});

test('counted is GitHub\'s own number, also when the floor decides', async () => {
  const gate = new DailyGate({ cap: 2, now: clock() });
  await gate.run({ count: async () => 1, create: created }, noDeadline);
  const refused = await gate.run({ count: async () => 1, create: created }, noDeadline);
  assert.equal(refused.ok, false);
  assert.equal(refused.counted, 1);
});

test('a creation without a usable issue number still raises the floor', async () => {
  const gate = new DailyGate({ cap: 5, now: clock() });
  await gate.run({ count: async () => 4, create: async () => ({ ok: true, labelled: true }) }, noDeadline);
  assert.equal((await gate.run({ count: async () => 4, create: created }, noDeadline)).ok, false);
});

test('a refused or uncertain creation raises nothing', async () => {
  const gate = new DailyGate({ cap: 5, now: clock() });
  const refused = await gate.run({ count: async () => 4, create: async () => ({ ok: false, status: 502 }) }, noDeadline);
  assert.deepEqual(refused, { ok: true, counted: 4, created: { ok: false, status: 502 } });
  await assert.rejects(
    gate.run({ count: async () => 4, create: async () => Promise.reject(new Error('dropped')) }, noDeadline),
    /dropped/,
  );
  assert.equal((await gate.run({ count: async () => 4, create: created }, noDeadline)).ok, true);
});

test('one at a time, start to finish: the next count waits for the creation', async () => {
  const gate = new DailyGate({ cap: 10, now: clock() });
  const events = [];
  const creating = deferred();
  const a = gate.run(
    {
      count: async () => (events.push('count a'), 0),
      create: async () => (events.push('create a'), creating.promise),
    },
    noDeadline,
  );
  const b = gate.run({ count: async () => (events.push('count b'), 1), create: created }, noDeadline);
  await until(() => events.includes('create a'), 'the first creation');
  assert.deepEqual(events, ['count a', 'create a']);
  creating.resolve({ ok: true });
  await Promise.all([a, b]);
  assert.deepEqual(events, ['count a', 'create a', 'count b']);
});

test('a failed count is passed on and does not block the queue', async () => {
  const gate = new DailyGate({ cap: 1, now: clock() });
  await assert.rejects(
    gate.run({ count: async () => Promise.reject(new Error('no')), create: created }, noDeadline),
    /no/,
  );
  assert.equal((await gate.run({ count: async () => 0, create: created }, noDeadline)).ok, true);
});

test('a waiter whose deadline passes leaves the queue without blocking the rest', async () => {
  const gate = new DailyGate({ cap: 10, now: clock() });
  const first = deferred();
  const a = gate.run({ count: () => first.promise, create: created }, noDeadline);
  const deadline = new AbortController();
  let bCounted = false;
  const b = gate.run({ count: async () => ((bCounted = true), 0), create: created }, deadline.signal);
  const c = gate.run({ count: async () => 0, create: created }, noDeadline);
  deadline.abort();
  await assert.rejects(b, DeadlineExceeded);
  first.resolve(0);
  assert.equal((await a).ok, true);
  assert.equal((await c).ok, true);
  assert.equal(bCounted, false);
});
