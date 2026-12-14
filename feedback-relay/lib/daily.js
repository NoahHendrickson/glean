// The daily cap. GitHub is the record: before each issue the relay counts the
// issues it created since 00:00 UTC (see countRelayIssuesSince in github.js).
//
// Within an instance, reports go one at a time, start to finish: a report
// counts, and if there is room creates its issue, before the next one may
// count. So two reports in one instance can never both see room for one.
//
// GitHub's list can lag behind a creation, so after a confirmed creation (a
// 201 from GitHub) the instance remembers "that day has at least this many":
// the larger of GitHub's count and the current floor, plus one. It uses the
// larger of that floor and GitHub's count for the same day. Only confirmed
// creations raise it; an uncertain outcome raises nothing and is found (or
// not) by the next count.
//
// Across instances the cap is best effort, and a creation that straddles
// midnight can land on either day (see the README).

import { untilDeadline } from './deadline.js';

const DAY_MS = 24 * 60 * 60 * 1000;

function startOfUtcDay(ms) {
  return Math.floor(ms / DAY_MS) * DAY_MS;
}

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
    this.floor = { day: null, count: 0 };
  }

  // Takes this report's turn, start to finish.
  // - count(dayStartMs, cap): how many relay issues GitHub has for that day
  //   (it may stop counting at cap); throws when it cannot tell.
  // - create(): makes the issue and returns { ok, status, ... }; throws when
  //   the outcome is unknown. A status of 201 counts as created even when ok
  //   is false (GitHub's answer lacked a usable issue number).
  // Returns { ok: true, counted, created } with create()'s result, or
  // { ok: false, counted, retryAfter } (seconds until the counted day ends)
  // when that day is full. counted is GitHub's own count, before the floor.
  // Errors from count or create are passed on.
  run({ count, create }, signal) {
    return this.queue.run(async () => {
      const day = startOfUtcDay(this.now());
      const counted = await count(day, this.cap);
      const known = this.floor.day === day ? Math.max(counted, this.floor.count) : counted;
      if (known >= this.cap) {
        return { ok: false, counted, retryAfter: Math.max(1, Math.ceil((day + DAY_MS - this.now()) / 1000)) };
      }
      const created = await create();
      if (created.ok || created.status === 201) this.floor = { day, count: known + 1 };
      return { ok: true, counted, created };
    }, signal);
  }
}
