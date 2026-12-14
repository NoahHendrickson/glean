// The daily cap. GitHub is the record: before each issue the relay counts the
// issues it created since 00:00 UTC (see countRelayIssuesSince in github.js).
// This class adds what a count alone cannot see, the issues that are being
// created right now, and makes the count-and-reserve step happen one request
// at a time within this instance.
//
// Across instances the cap is best effort: two instances can count at the
// same moment and both see room.

import { untilDeadline } from './deadline.js';

const DAY_MS = 24 * 60 * 60 * 1000;

function startOfUtcDay(ms) {
  return Math.floor(ms / DAY_MS) * DAY_MS;
}

function secondsUntilNextUtcDay(ms) {
  return Math.max(1, Math.ceil((startOfUtcDay(ms) + DAY_MS - ms) / 1000));
}

// How long a reservation whose creation had an uncertain outcome (timeout,
// dropped connection) keeps counting, in case the issue exists after all.
const UNCERTAIN_HOLD_MS = 60 * 1000;

// Runs tasks one at a time. A waiter whose deadline passes leaves the queue
// without blocking the ones behind it.
class Queue {
  constructor() {
    this.tail = Promise.resolve();
  }

  async run(task, signal) {
    const previous = this.tail;
    let done;
    const mine = new Promise((resolve) => {
      done = resolve;
    });
    this.tail = previous.then(() => mine);
    try {
      await untilDeadline(previous, signal);
    } catch (err) {
      // Our turn has not come; hand it on once it does.
      previous.then(done);
      throw err;
    }
    try {
      return await task();
    } finally {
      done();
    }
  }
}

export class DailyGate {
  constructor({ cap, now = Date.now }) {
    this.cap = cap;
    this.now = now;
    this.queue = new Queue();
    this.pending = new Set(); // { day, until } for creations not known to have finished
  }

  pendingFor(day) {
    const t = this.now();
    let n = 0;
    for (const r of this.pending) {
      if (r.until <= t || r.day < day) this.pending.delete(r);
      else if (r.day === day) n++;
    }
    return n;
  }

  // count(dayStartMs, cap) returns how many relay issues GitHub has for that
  // day (it may stop counting at cap), or throws. Returns { ok: true, release } or { ok: false, retryAfter }.
  // Call release('done') once the issue exists or creation definitely failed,
  // release('uncertain') when its outcome is unknown.
  reserve(count, signal) {
    return this.queue.run(async () => {
      for (let attempt = 0; attempt < 3; attempt++) {
        const day = startOfUtcDay(this.now());
        const existing = await count(day, this.cap);
        // A count that comes back after midnight belongs to the day before.
        if (startOfUtcDay(this.now()) !== day) continue;
        if (existing + this.pendingFor(day) >= this.cap) {
          return { ok: false, retryAfter: secondsUntilNextUtcDay(this.now()) };
        }
        const reservation = { day, until: Infinity };
        this.pending.add(reservation);
        const release = (outcome) => {
          if (outcome === 'uncertain') reservation.until = this.now() + UNCERTAIN_HOLD_MS;
          else this.pending.delete(reservation);
        };
        return { ok: true, release };
      }
      throw new Error('The day kept changing while counting.');
    }, signal);
  }
}
