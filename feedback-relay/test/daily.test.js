import { makeClock as clock, NOON } from './helpers.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { DailyGate } from '../lib/daily.js';
import { DeadlineExceeded } from '../lib/deadline.js';

const never = new AbortController().signal;

test('reserves while the count plus pending reservations is under the cap', async () => {
  const gate = new DailyGate({ cap: 3, now: clock() });
  const a = await gate.reserve(async () => 1, never);
  const b = await gate.reserve(async () => 1, never);
  assert.equal(a.ok, true);
  assert.equal(b.ok, true);
  const c = await gate.reserve(async () => 1, never);
  assert.equal(c.ok, false);
  assert.equal(c.retryAfter, 12 * 3600);
});

test('a released reservation stops counting; an uncertain one counts for a minute', async () => {
  const now = clock();
  const gate = new DailyGate({ cap: 1, now });
  const a = await gate.reserve(async () => 0, never);
  a.release('done');
  const b = await gate.reserve(async () => 0, never);
  assert.equal(b.ok, true);
  b.release('uncertain');
  assert.equal((await gate.reserve(async () => 0, never)).ok, false);
  now.set(NOON + 61 * 1000);
  assert.equal((await gate.reserve(async () => 0, never)).ok, true);
});

test('reservations from an earlier day do not count against today', async () => {
  const now = clock(Date.UTC(2026, 11, 14, 23, 59, 0));
  const gate = new DailyGate({ cap: 1, now });
  assert.equal((await gate.reserve(async () => 0, never)).ok, true);
  now.set(Date.UTC(2026, 11, 15, 0, 1, 0));
  assert.equal((await gate.reserve(async () => 0, never)).ok, true);
});

test('the count is asked for the day it is about, and asked again if the day changed', async () => {
  const now = clock(Date.UTC(2026, 11, 14, 23, 59, 59));
  const gate = new DailyGate({ cap: 5, now });
  const asked = [];
  const result = await gate.reserve(async (day) => {
    asked.push(day);
    if (asked.length === 1) now.set(Date.UTC(2026, 11, 15, 0, 0, 1));
    return asked.length === 1 ? 5 : 0;
  }, never);
  assert.equal(result.ok, true);
  assert.deepEqual(asked, [Date.UTC(2026, 11, 14), Date.UTC(2026, 11, 15)]);
});

test('one at a time: the second count starts after the first reservation is made', async () => {
  const gate = new DailyGate({ cap: 1, now: clock() });
  let running = 0;
  let overlap = false;
  const count = async () => {
    running++;
    if (running > 1) overlap = true;
    await new Promise((r) => setTimeout(r, 10));
    running--;
    return 0;
  };
  const [a, b] = await Promise.all([gate.reserve(count, never), gate.reserve(count, never)]);
  assert.equal(overlap, false);
  assert.deepEqual([a.ok, b.ok].sort(), [false, true]);
});

test('a failed count is passed on and does not block the queue', async () => {
  const gate = new DailyGate({ cap: 1, now: clock() });
  await assert.rejects(gate.reserve(async () => {
    throw new Error('no');
  }, never));
  assert.equal((await gate.reserve(async () => 0, never)).ok, true);
});

test('a waiter whose deadline passes leaves the queue without blocking the rest', async () => {
  const gate = new DailyGate({ cap: 10, now: clock() });
  let finishFirst;
  const first = gate.reserve(() => new Promise((r) => (finishFirst = r)), never);
  const controller = new AbortController();
  const second = gate.reserve(async () => 0, controller.signal);
  const third = gate.reserve(async () => 0, never);
  controller.abort();
  await assert.rejects(second, DeadlineExceeded);
  finishFirst(0);
  assert.equal((await first).ok, true);
  assert.equal((await third).ok, true);
});

test('Retry-After on a full day is the time to the next UTC day', async () => {
  for (const [at, expected] of [
    [Date.UTC(2026, 0, 1, 23, 59, 30), 30],
    [Date.UTC(2026, 0, 1, 0, 0, 0), 86400],
  ]) {
    const gate = new DailyGate({ cap: 1, now: clock(at) });
    assert.equal((await gate.reserve(async () => 1, never)).retryAfter, expected);
  }
});
