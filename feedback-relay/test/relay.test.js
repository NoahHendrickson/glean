import { mockGitHub, fakeRepo, relayIssue, otherIssue, issueResponse, post, deferred, never, until, makeClock, NOON as NOW, MARKER, OWNER } from './helpers.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { handleRequest, readConfig } from '../lib/relay.js';
import { RateLimiter } from '../lib/ratelimit.js';
import { DailyGate } from '../lib/daily.js';

const DAY = 24 * 60 * 60 * 1000;
const TOKEN = 'test-token-not-real';
const LIMIT = { timeout: 5000 };

// signal: the request's deadline. By default it never fires; deadline tests
// pass an AbortController's signal and abort it themselves.
function setup({ env, routes, repo, perIp = 5, cap = 50, clock = makeClock(), signal } = {}) {
  const fake = repo ?? fakeRepo();
  const github = mockGitHub(
    routes ?? {
      'GET /issues': fake.list,
      'POST /issues': fake.create(clock),
    },
  );
  const logs = [];
  const deps = {
    config: readConfig(env ?? { GITHUB_TOKEN: TOKEN }),
    fetch: github.fetch,
    limiter: new RateLimiter({ perIpLimit: perIp, now: clock }),
    daily: new DailyGate({ cap, now: clock }),
    logins: new Map(),
    now: clock,
    log: (line) => logs.push(line),
    signal: signal ?? new AbortController().signal,
  };
  const run = (req, extra = {}) => handleRequest(req, { ...deps, ...extra });
  return { deps, github, logs, fake, clock, run };
}

async function read(res) {
  const text = await res.text();
  return { status: res.status, headers: res.headers, body: text ? JSON.parse(text) : null, text };
}

const valid = { kind: 'bug', text: 'Replay stops after an hour\nSteps: record for an hour.', app: { version: '0.4.6' } };
const from = (n) => post(valid, { headers: { 'x-real-ip': `198.51.100.${n}` } });
const todayAt = (h) => NOW - 12 * 3600 * 1000 + h * 3600 * 1000;

// ---------------------------------------------------------------- basics

test('creates an issue and answers 201 with its number and URL', async () => {
  const { run, github } = setup();
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 201);
  assert.deepEqual(res.body, { ok: true, number: 1000, url: 'https://github.com/NoahHendrickson/reverie/issues/1000' });
  assert.match(res.headers.get('content-type'), /application\/json/);

  const create = github.calls.find((c) => c.method === 'POST' && c.path === '/issues');
  assert.equal(create.body.title, 'Bug: Replay stops after an hour');
  assert.deepEqual(create.body.labels, ['from-app', 'bug']);
  assert.ok(create.body.body.startsWith(MARKER + '\n'));
  assert.match(create.body.body, /Replay stops after an hour/);
  assert.match(create.body.body, /Version   0\.4\.6/);
  assert.equal(create.headers.Authorization, `Bearer ${TOKEN}`);
});

test('uses GITHUB_REPO when set and the default otherwise', async () => {
  const b = setup({ env: { GITHUB_TOKEN: TOKEN, GITHUB_REPO: 'someone/reverie' } });
  await b.run(post(valid));
  const repoCalls = (s) => s.github.calls.filter((c) => c.path !== '/user');
  assert.ok(repoCalls(b).length > 0);
  assert.ok(repoCalls(b).every((c) => c.url.startsWith('https://api.github.com/repos/someone/reverie/')));

  const c = setup();
  await c.run(post(valid));
  assert.ok(repoCalls(c).every((call) => call.url.startsWith('https://api.github.com/repos/NoahHendrickson/reverie/')));
});

test('answers 503 without a token and never calls GitHub', async () => {
  const { run, github } = setup({ env: {} });
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 503);
  assert.deepEqual(res.body, { ok: false, error: 'The relay is not configured yet.' });
  assert.equal(github.calls.length, 0);
});

test('answers 503 for an invalid GITHUB_REPO', async () => {
  const { run } = setup({ env: { GITHUB_TOKEN: TOKEN, GITHUB_REPO: 'not a repo' } });
  assert.equal((await run(post(valid))).status, 503);
});

test('validation runs before the configuration check', async () => {
  const { run } = setup({ env: {} });
  const res = await read(await run(post({ kind: 'nope', text: 'x' })));
  assert.equal(res.status, 400);
  assert.equal(res.body.ok, false);
});

test('405 for other methods, 204 with Allow for OPTIONS', async () => {
  const { run } = setup();
  for (const method of ['GET', 'PUT', 'DELETE', 'PATCH']) {
    const res = await read(await run(new Request('https://relay.test/api/feedback', { method })));
    assert.equal(res.status, 405);
    assert.equal(res.body.ok, false);
    assert.equal(res.headers.get('allow'), 'POST, OPTIONS');
  }
  const opt = await run(new Request('https://relay.test/api/feedback', { method: 'OPTIONS' }));
  assert.equal(opt.status, 204);
  assert.equal(opt.headers.get('allow'), 'POST, OPTIONS');
  assert.equal(opt.headers.get('access-control-allow-origin'), null);
});

test('400 for a wrong content type, broken JSON and bad UTF-8', async () => {
  const { run } = setup();
  const wrongType = await read(await run(post(valid, { headers: { 'content-type': 'text/plain' } })));
  assert.equal(wrongType.status, 400);
  const broken = await read(await run(post(null, { raw: '{"kind": "bug",' })));
  assert.deepEqual(broken.body, { ok: false, error: 'The body is not valid JSON.' });
  const badUtf8 = await run(post(null, { raw: new Uint8Array([0x7b, 0xff, 0x7d]) }));
  assert.equal(badUtf8.status, 400);
  const charset = await run(post(valid, { headers: { 'content-type': 'application/json; charset=utf-8' } }));
  assert.equal(charset.status, 201);
});

test('400 for a body over 16 KB, by Content-Length and by actual size', async () => {
  const { run, github } = setup();
  const big = JSON.stringify({ kind: 'bug', text: 'a'.repeat(17000) });
  const declared = await read(
    await run(post(null, { raw: big, headers: { 'content-length': String(Buffer.byteLength(big)) } })),
  );
  assert.deepEqual(declared.body, { ok: false, error: 'The body is larger than 16 KB.' });
  const streamed = await read(await run(post(null, { raw: big })));
  assert.equal(streamed.status, 400);
  assert.equal(streamed.body.error, 'The body is larger than 16 KB.');
  // Exactly 16 KB is still read (and then rejected for its text length, not its size).
  const edge = JSON.stringify({ kind: 'bug', text: 'a'.repeat(16384 - 24) });
  assert.equal(Buffer.byteLength(edge), 16384);
  const edgeRes = await read(await run(post(null, { raw: edge })));
  assert.match(edgeRes.body.error, /longer than 4000/);
  // One byte more is refused for its size.
  const over = JSON.stringify({ kind: 'bug', text: 'a'.repeat(16384 - 23) });
  const overRes = await read(await run(post(null, { raw: over })));
  assert.equal(overRes.body.error, 'The body is larger than 16 KB.');
  assert.equal(github.calls.length, 0);
});

test('429 with Retry-After once a caller has sent too many', async () => {
  const { run } = setup({ perIp: 2 });
  assert.equal((await run(post(valid))).status, 201);
  assert.equal((await run(post(valid))).status, 201);
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 429);
  assert.equal(res.body.ok, false);
  assert.equal(res.headers.get('retry-after'), '3600');
  // A different address is still served.
  assert.equal((await run(from(9))).status, 201);
});

// ---------------------------------------------------------------- daily cap

test('daily cap: counts the relay issues created today by their marker, labelled or not', async () => {
  const repo = fakeRepo([
    relayIssue(todayAt(1)), // no labels at all
    relayIssue(todayAt(2), { labels: [{ name: 'bug' }] }),
    relayIssue(todayAt(3), { labels: [{ name: 'from-app' }] }),
    otherIssue(todayAt(4), { labels: [{ name: 'from-app' }] }), // labelled by hand, not written by the relay
    relayIssue(todayAt(5), { pull_request: { url: 'x' } }), // a pull request is never counted
    relayIssue(NOW - DAY), // yesterday
    relayIssue(NOW - 2 * DAY, { updated_at: new Date(todayAt(6)).toISOString() }), // old, but updated today
  ]);
  const three = setup({ repo, cap: 3 });
  const refused = await read(await three.run(post(valid)));
  assert.equal(refused.status, 429);
  assert.equal(refused.headers.get('retry-after'), String(12 * 3600));
  assert.equal(three.github.count('POST', '/issues'), 0);

  const four = setup({ repo, cap: 4 });
  assert.equal((await four.run(post(valid))).status, 201);
  // The issue just created counts too, whether or not its labels stuck.
  assert.equal((await four.run(from(2))).status, 429);
});

test('daily cap: issues opened by other accounts with the marker do not count', async () => {
  const forged = Array.from({ length: 5 }, (_, i) => relayIssue(todayAt(2) + i, { user: { login: 'stranger' } }));
  const repo = fakeRepo([relayIssue(todayAt(1)), ...forged]);
  const s = setup({ repo, cap: 2 });
  assert.equal((await s.run(post(valid))).status, 201);
  // The list was asked for the token's own issues only.
  assert.ok(s.github.calls.some((c) => c.path === '/issues' && c.query.get('creator') === OWNER));
  assert.equal((await s.run(from(2))).status, 429);
});

test('daily cap: entries from another account are skipped even if the list ignored the creator filter', async () => {
  const forged = Array.from({ length: 5 }, (_, i) => relayIssue(todayAt(2) + i, { user: { login: 'stranger' } }));
  const repo = fakeRepo([relayIssue(todayAt(1)), ...forged]);
  const routes = {
    'GET /issues': (body, call) => {
      call.query.delete('creator');
      return repo.list(body, call);
    },
    'POST /issues': () => [201, issueResponse(77)],
  };
  assert.equal((await setup({ routes, cap: 2 }).run(post(valid))).status, 201);
});

for (const [name, route] of [
  ['GitHub refuses it', () => [401, { message: 'Bad credentials' }]],
  ['the answer has no login', () => [200, { id: 1 }]],
  ['GitHub cannot be reached', () => {
    throw new TypeError('fetch failed');
  }],
]) {
  test(`daily cap fails closed when the token's account cannot be read: ${name}`, async () => {
    const s = setup({ routes: { 'GET /user': route, 'GET /issues': () => [200, []], 'POST /issues': () => [201, issueResponse(1)] } });
    const res = await read(await s.run(post(valid)));
    assert.equal(res.status, 502);
    assert.equal(s.github.count('GET', '/issues'), 0);
    assert.equal(s.github.count('POST', '/issues'), 0);
  });
}

test("the token's login is asked once per instance", async () => {
  const s = setup();
  await s.run(from(1));
  await s.run(from(2));
  assert.equal(s.github.count('GET', '/user'), 1);
  assert.equal(s.deps.logins.get(TOKEN), OWNER);
});

test('daily cap: an issue created exactly at midnight counts (GitHub\'s since is exclusive)', async () => {
  const midnight = NOW - 12 * 3600 * 1000;
  const repo = fakeRepo([
    relayIssue(midnight),
    relayIssue(midnight + 1),
    relayIssue(midnight - 1), // yesterday, a millisecond before midnight
  ]);
  const s = setup({ repo, cap: 2 });
  assert.equal((await s.run(post(valid))).status, 429);
  const list = s.github.calls.find((c) => c.path === '/issues');
  assert.equal(list.query.get('since'), new Date(midnight - 1000).toISOString());
});

test('daily cap: issues created by the unlabelled fallback still count', async () => {
  const repo = fakeRepo();
  const clock = makeClock();
  const routes = {
    'GET /issues': repo.list,
    'POST /labels': () => [403, { message: 'Forbidden' }],
    'POST /issues': (body) =>
      body.labels
        ? [422, { message: 'Validation Failed', errors: [{ resource: 'Label', code: 'invalid', field: 'name' }] }]
        : repo.create(clock)(body),
  };
  const s = setup({ repo, routes, clock, cap: 2 });
  assert.equal((await s.run(from(1))).status, 201);
  assert.equal((await s.run(from(2))).status, 201);
  assert.equal((await s.run(from(3))).status, 429);
  assert.equal(repo.items.length, 2);
});

for (const [name, route] of [
  ['answers 500', () => [500, { message: 'oops' }]],
  ['rate-limits the relay', () => [429, { message: 'API rate limit exceeded' }]],
  ['answers something that is not a list', () => [200, { message: 'odd' }]],
  ['cannot be reached', () => {
    throw new TypeError('fetch failed');
  }],
]) {
  test(`daily cap fails closed: when the count ${name}, the answer is 502 and nothing is created`, async () => {
    const { run, github } = setup({ routes: { 'GET /issues': route, 'POST /issues': () => [201, issueResponse(1)] } });
    const res = await read(await run(post(valid)));
    assert.equal(res.status, 502);
    assert.equal(res.body.ok, false);
    assert.equal(github.count('POST', '/issues'), 0);
  });
}

test('daily cap: pages past other issues and pull requests so nothing is undercounted', async () => {
  const busy = Array.from({ length: 150 }, (_, i) =>
    otherIssue(todayAt(11) + i, i % 2 ? { pull_request: { url: 'x' } } : {}),
  );
  const two = fakeRepo([...busy, relayIssue(todayAt(1)), relayIssue(todayAt(2))]);
  const allowed = setup({ repo: two, cap: 3 });
  assert.equal((await allowed.run(post(valid))).status, 201);

  const three = fakeRepo([...busy, relayIssue(todayAt(1)), relayIssue(todayAt(2)), relayIssue(todayAt(3))]);
  const refused = setup({ repo: three, cap: 3 });
  assert.equal((await refused.run(post(valid))).status, 429);
  assert.ok(refused.github.calls.some((c) => c.path === '/issues' && c.query.get('page') === '2'));
});

test('daily cap: too many issues today to count within the page limit fails closed', async () => {
  const flood = Array.from({ length: 1000 }, (_, i) => otherIssue(todayAt(1) + i));
  const { run, github } = setup({ repo: fakeRepo(flood), cap: 3 });
  assert.equal((await run(post(valid))).status, 502);
  assert.equal(github.count('POST', '/issues'), 0);
  assert.ok(github.count('GET', '/issues') <= 5);
});

test('daily cap: a full day is refused with Retry-After until the next UTC day', async () => {
  const repo = fakeRepo(Array.from({ length: 50 }, (_, i) => relayIssue(todayAt(1) + i)));
  const res = await read(await setup({ repo }).run(post(valid)));
  assert.equal(res.status, 429);
  assert.equal(res.headers.get('retry-after'), String(12 * 3600));
});

test('one report at a time: the second does not start counting until the first has finished creating', async () => {
  const repo = fakeRepo(Array.from({ length: 10 }, (_, i) => relayIssue(todayAt(1) + i)));
  const clock = makeClock();
  const countA = deferred();
  const createA = deferred();
  let counts = 0;
  const routes = {
    'GET /issues': async (body, call) => {
      counts++;
      if (counts === 1) await countA.promise;
      return repo.list(body, call);
    },
    'POST /issues': async (body) => {
      if (repo.items.length === 10) await createA.promise;
      return repo.create(clock)(body);
    },
  };
  const s = setup({ repo, routes, clock });
  const a = s.run(from(1));
  const b = s.run(from(2));
  await until(() => counts === 1, 'the first count');
  countA.resolve();
  await until(() => s.github.count('POST', '/issues') === 1, 'the first creation');
  // A has counted and is creating; B has not even asked GitHub yet.
  assert.equal(counts, 1);
  createA.resolve();
  assert.equal((await a).status, 201);
  assert.equal((await b).status, 201);
  assert.deepEqual(
    s.github.calls.map((c) => `${c.method} ${c.path}`),
    // The login is asked once and kept for the instance.
    ['GET /user', 'GET /issues', 'POST /issues', 'GET /issues', 'POST /issues'],
  );
});

test('two reports at once at 49 of 50: the second counts after the first created, and is refused', async () => {
  const repo = fakeRepo(Array.from({ length: 49 }, (_, i) => relayIssue(todayAt(1) + i)));
  const clock = makeClock();
  const createA = deferred();
  const routes = {
    'GET /issues': repo.list,
    'POST /issues': async (body) => {
      await createA.promise;
      return repo.create(clock)(body);
    },
  };
  const s = setup({ repo, routes, clock, cap: 50 });
  const a = s.run(from(1));
  const b = s.run(from(2));
  await until(() => s.github.count('POST', '/issues') === 1, 'the first creation');
  assert.equal(s.github.count('GET', '/issues'), 1);
  createA.resolve();
  assert.equal((await a).status, 201);
  assert.equal((await b).status, 429);
  assert.equal(s.github.count('POST', '/issues'), 1);
});

test('floor: a confirmed creation counts even while GitHub\'s list does not show it yet', async () => {
  // A list that lags: it never shows issues created during the test.
  const existing = Array.from({ length: 49 }, (_, i) => relayIssue(todayAt(1) + i));
  const clock = makeClock();
  const lagging = fakeRepo(existing);
  let next = 500;
  const routes = { 'GET /issues': lagging.list, 'POST /issues': () => [201, issueResponse(next++)] };
  const s = setup({ routes, clock, cap: 50 });
  assert.equal((await s.run(from(1))).status, 201);
  const refused = await read(await s.run(from(2)));
  assert.equal(refused.status, 429);
  assert.equal(refused.headers.get('retry-after'), String(12 * 3600));
  // The floor belongs to its day: tomorrow GitHub's count alone decides.
  clock.set(NOW + DAY);
  assert.equal((await s.run(from(3))).status, 201);
});

test('floor: it grows from the larger of the count and the floor (48 of 50, list lagging: 201, 201, 429)', async () => {
  const lagging = fakeRepo(Array.from({ length: 48 }, (_, i) => relayIssue(todayAt(1) + i)));
  let next = 600;
  const routes = { 'GET /issues': lagging.list, 'POST /issues': () => [201, issueResponse(next++)] };
  const s = setup({ routes, cap: 50 });
  const statuses = [];
  for (const n of [1, 2, 3]) statuses.push((await s.run(from(n))).status);
  assert.deepEqual(statuses, [201, 201, 429]);
});

test('floor: a 201 without a usable issue number still counts as created', async () => {
  const lagging = fakeRepo(Array.from({ length: 49 }, (_, i) => relayIssue(todayAt(1) + i)));
  const routes = { 'GET /issues': lagging.list, 'POST /issues': () => [201, { title: 'no number' }] };
  const s = setup({ routes, cap: 50 });
  assert.equal((await s.run(from(1))).status, 201);
  assert.equal((await s.run(from(2))).status, 429);
  assert.equal(s.github.count('POST', '/issues'), 1);
});

test('three reports at once: 49 of 50 gives one issue, 48 of 50 gives two (list lagging)', async () => {
  for (const [existing, expected, posts] of [
    [49, [201, 429, 429], 1],
    [48, [201, 201, 429], 2],
  ]) {
    const lagging = fakeRepo(Array.from({ length: existing }, (_, i) => relayIssue(todayAt(1) + i)));
    let next = 700;
    const routes = { 'GET /issues': lagging.list, 'POST /issues': () => [201, issueResponse(next++)] };
    const s = setup({ routes, cap: 50 });
    const statuses = (await Promise.all([s.run(from(1)), s.run(from(2)), s.run(from(3))])).map((r) => r.status);
    assert.deepEqual(statuses, expected);
    assert.equal(s.github.count('POST', '/issues'), posts);
  }
});

test('the log line carries counted: the number GitHub reported, not the floor', async () => {
  const lagging = fakeRepo(Array.from({ length: 3 }, (_, i) => relayIssue(todayAt(1) + i)));
  let next = 800;
  const routes = { 'GET /issues': lagging.list, 'POST /issues': () => [201, issueResponse(next++)] };
  const s = setup({ routes, cap: 5 });
  for (const n of [1, 2, 3]) await s.run(from(n));
  const lines = s.logs.map((l) => JSON.parse(l));
  assert.deepEqual(lines.map((l) => l.outcome), ['created', 'created', 'limited_daily']);
  // GitHub kept saying 3; the floor rose to 4 and then 5, and is not logged.
  assert.deepEqual(lines.map((l) => l.counted), [3, 3, 3]);
});

test('counted is absent when the count could not be taken', async () => {
  const s = setup({ routes: { 'GET /issues': () => [500, {}] } });
  await s.run(post(valid));
  assert.equal(Object.hasOwn(JSON.parse(s.logs[0]), 'counted'), false);
});

test('a fault while building the issue is the 500 error and never reaches the queue or GitHub', async () => {
  // Building the body pads the app-field labels; validation never pads.
  // Making padEnd throw stands in for a bug in the builders.
  const s = setup();
  let gateEntered = false;
  const run = s.deps.daily.run.bind(s.deps.daily);
  s.deps.daily.run = (...args) => {
    gateEntered = true;
    return run(...args);
  };
  const padEnd = String.prototype.padEnd;
  String.prototype.padEnd = () => {
    throw new Error('builder bug');
  };
  let res;
  try {
    res = await read(await s.run(post(valid)));
  } finally {
    String.prototype.padEnd = padEnd;
  }
  assert.equal(res.status, 500);
  assert.equal(JSON.parse(s.logs[0]).outcome, 'error');
  assert.equal(gateEntered, false);
  assert.equal(s.github.calls.length, 0);
});

for (const [name, route] of [
  ['GitHub answers 502', () => [502, { message: 'Bad Gateway' }]],
  ['GitHub answers 504', () => [504, { message: 'Gateway Timeout' }]],
  ['the connection drops', () => {
    throw new TypeError('socket hang up');
  }],
]) {
  test(`when ${name} on creation: 502, no retry, nothing raised; the next report is judged by GitHub's count`, async () => {
    const repo = fakeRepo(Array.from({ length: 49 }, (_, i) => relayIssue(todayAt(1) + i)));
    const clock = makeClock();
    let first = true;
    const routes = {
      'GET /issues': repo.list,
      'POST /issues': (body) => {
        if (first) {
          first = false;
          return route();
        }
        return repo.create(clock)(body);
      },
    };
    const s = setup({ repo, routes, clock, cap: 50 });
    assert.equal((await s.run(from(1))).status, 502);
    assert.equal(s.github.count('POST', '/issues'), 1);
    assert.equal((await s.run(from(2))).status, 201);
    assert.equal((await s.run(from(3))).status, 429);
  });
}

test('a count that comes back after midnight full is refused only until that day has ended', async () => {
  const clock = makeClock(Date.UTC(2026, 11, 14, 23, 59, 59, 900));
  const repo = fakeRepo(Array.from({ length: 50 }, (_, i) => relayIssue(Date.UTC(2026, 11, 14, 12) + i)));
  const routes = {
    'GET /issues': (body, call) => {
      clock.set(Date.UTC(2026, 11, 15, 0, 0, 0, 100));
      return repo.list(body, call);
    },
    'POST /issues': repo.create(clock),
  };
  const s = setup({ repo, routes, clock, cap: 50 });
  const res = await read(await s.run(from(1)));
  assert.equal(res.status, 429);
  assert.equal(res.headers.get('retry-after'), '1');
  // The next report counts the new day.
  assert.equal((await s.run(from(2))).status, 201);
});

// ---------------------------------------------------------------- creating the issue

const LABEL_422 = { message: 'Validation Failed', errors: [{ resource: 'Label', code: 'invalid', field: 'name' }] };

test('creates missing labels when GitHub says the labels are the problem, then retries', async () => {
  const labelsCreated = [];
  let attempts = 0;
  const { run } = setup({
    routes: {
      'GET /issues': () => [200, []],
      'POST /labels': (body) => {
        labelsCreated.push(body.name);
        return [201, { name: body.name }];
      },
      'POST /issues': (body) => {
        attempts++;
        return attempts === 1 ? [422, LABEL_422] : [201, issueResponse(9, body.labels)];
      },
    },
  });
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 201);
  assert.deepEqual(labelsCreated, ['from-app', 'bug']);
  assert.equal(attempts, 2);
});

test('falls back to no labels when labels still cannot be used', async () => {
  const bodies = [];
  const { run } = setup({
    routes: {
      'GET /issues': () => [200, []],
      'POST /labels': () => [201, {}],
      'POST /issues': (body) => {
        bodies.push(body);
        return body.labels ? [422, LABEL_422] : [201, issueResponse(10)];
      },
    },
  });
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 201);
  assert.equal(res.body.number, 10);
  assert.equal(bodies.length, 3);
  assert.equal(bodies[2].labels, undefined);
});

for (const [name, data] of [
  ['about the title', { message: 'Validation Failed', errors: [{ resource: 'Issue', field: 'title', code: 'custom' }] }],
  ['without details (as when refused as spam)', { message: 'Validation Failed' }],
]) {
  test(`a 422 ${name} is a 502 at once: no label requests, one creation attempt`, async () => {
    const { run, github } = setup({
      routes: {
        'GET /issues': () => [200, []],
        'POST /labels': () => [201, {}],
        'POST /issues': () => [422, data],
      },
    });
    const res = await read(await run(post(valid)));
    assert.equal(res.status, 502);
    assert.equal(github.count('POST', '/labels'), 0);
    assert.equal(github.count('POST', '/issues'), 1);
  });
}

test('a label that already exists counts as created; the labelled retry follows', async () => {
  const exists = { message: 'Validation Failed', errors: [{ resource: 'Label', code: 'already_exists', field: 'name' }] };
  const bodies = [];
  const { run } = setup({
    routes: {
      'GET /issues': () => [200, []],
      'POST /labels': (body) => (body.name === 'bug' ? [422, exists] : [201, {}]),
      'POST /issues': (body) => {
        bodies.push(body);
        return bodies.length === 1 ? [422, LABEL_422] : [201, issueResponse(12, body.labels)];
      },
    },
  });
  assert.equal((await run(post(valid))).status, 201);
  assert.deepEqual(bodies.map((b) => Boolean(b.labels)), [true, true]);
});

test('already_exists about something other than a label means labels are unavailable', async () => {
  const other = { message: 'Validation Failed', errors: [{ resource: 'Issue', code: 'already_exists', field: 'name' }] };
  const bodies = [];
  const { run } = setup({
    routes: {
      'GET /issues': () => [200, []],
      'POST /labels': () => [422, other],
      'POST /issues': (body) => {
        bodies.push(body);
        if (bodies.length === 1) return [422, LABEL_422];
        return body.labels ? [403, { message: 'Forbidden' }] : [201, issueResponse(14)];
      },
    },
  });
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 201);
  assert.deepEqual(bodies.map((b) => Boolean(b.labels)), [true, false]);
});

test('any other 422 from label creation means labels are unavailable: straight to the unlabelled creation', async () => {
  const invalid = { message: 'Validation Failed', errors: [{ resource: 'Label', code: 'invalid', field: 'color' }] };
  const bodies = [];
  const { run } = setup({
    routes: {
      'GET /issues': () => [200, []],
      'POST /labels': () => [422, invalid],
      'POST /issues': (body) => {
        bodies.push(body);
        if (bodies.length === 1) return [422, LABEL_422];
        // A labelled retry would be refused; it must not be what decides.
        return body.labels ? [403, { message: 'Forbidden' }] : [201, issueResponse(13)];
      },
    },
  });
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 201);
  assert.equal(res.body.number, 13);
  assert.deepEqual(bodies.map((b) => Boolean(b.labels)), [true, false]);
});

test('a network failure while creating labels still reaches the unlabelled creation', async () => {
  const bodies = [];
  const { run } = setup({
    routes: {
      'GET /issues': () => [200, []],
      'POST /labels': () => {
        throw new TypeError('fetch failed');
      },
      'POST /issues': (body) => {
        bodies.push(body);
        return body.labels ? [422, LABEL_422] : [201, issueResponse(11)];
      },
    },
  });
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 201);
  assert.equal(res.body.number, 11);
  assert.equal(bodies.at(-1).labels, undefined);
});

test('a creation whose outcome is uncertain is never repeated', async () => {
  const { run, github } = setup({
    routes: {
      'GET /issues': () => [200, []],
      'POST /issues': () => {
        throw new TypeError('socket hang up');
      },
    },
  });
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 502);
  assert.deepEqual(res.body, { ok: false, error: 'GitHub could not be reached. Please try again later.' });
  assert.equal(github.count('POST', '/issues'), 1);
});

test('the URL in the answer is always built from the repo and the number, never taken from GitHub', async () => {
  for (const data of [
    { number: 15 },
    { number: 15, html_url: 'http://evil.example/x' },
    { number: 15, html_url: 7 },
    { number: 15, html_url: 'https://github.com/someone/else/issues/999' },
    { number: 15, html_url: `https://github.com/NoahHendrickson/reverie/issues/15?${'x'.repeat(5000)}` },
  ]) {
    const { run } = setup({ routes: { 'GET /issues': () => [200, []], 'POST /issues': () => [201, data] } });
    const res = await read(await run(post(valid)));
    assert.equal(res.status, 201);
    assert.deepEqual(res.body, { ok: true, number: 15, url: 'https://github.com/NoahHendrickson/reverie/issues/15' });
  }
});

test('201 without a positive whole issue number answers 201 with no number or link, and the write is not repeated', async () => {
  for (const data of [{}, { number: 0 }, { number: -3 }, { number: 1.5 }, { number: '15' }, null]) {
    const { run, github, logs } = setup({ routes: { 'GET /issues': () => [200, []], 'POST /issues': () => [201, data] } });
    const res = await read(await run(post(valid)));
    assert.equal(res.status, 201, JSON.stringify(data));
    assert.deepEqual(res.body, { ok: true });
    assert.equal(github.count('POST', '/issues'), 1);
    const entry = JSON.parse(logs[0]);
    assert.equal(entry.outcome, 'created_unconfirmed');
    assert.equal(entry.issue, undefined);
  }
});

test('502 when GitHub refuses, without leaking its error or the token', async () => {
  const { run, logs } = setup({
    routes: {
      'GET /issues': () => [200, []],
      'POST /issues': () => [401, { message: `Bad credentials for ${TOKEN}`, documentation_url: 'x' }],
    },
  });
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 502);
  assert.deepEqual(res.body, { ok: false, error: 'GitHub did not accept the report. Please try again later.' });
  assert.ok(!res.text.includes(TOKEN));
  assert.ok(!res.text.includes('Bad credentials'));
  assert.ok(!logs.join('\n').includes(TOKEN));
  assert.equal(JSON.parse(logs[0]).githubStatus, 401);
});

// ---------------------------------------------------------------- one deadline

// Runs a request with a deadline the test fires itself once GitHub has been
// reached (when: a check on the mock's calls).
async function abortedWhen(s, req, when) {
  const deadline = new AbortController();
  const pending = s.run(req, { signal: deadline.signal });
  await until(when, 'GitHub to be reached');
  deadline.abort();
  return read(await pending);
}

test('deadline: a count that never answers is a JSON 502, and nothing is created', async () => {
  const s = setup({ routes: { 'GET /issues': never, 'POST /issues': () => [201, issueResponse(1)] } });
  const res = await abortedWhen(s, post(valid), () => s.github.count('GET', '/issues') === 1);
  assert.equal(res.status, 502);
  assert.deepEqual(res.body, { ok: false, error: 'The report could not be sent in time. Please try again later.' });
  assert.equal(s.github.count('POST', '/issues'), 0);
  assert.equal(JSON.parse(s.logs[0]).outcome, 'timeout');
  assert.equal(JSON.parse(s.logs[0]).step, 'count');
});

test('deadline: the call itself is cancelled with the request\'s own signal', async () => {
  const s = setup({ routes: { 'GET /issues': never } });
  const deadline = new AbortController();
  const pending = s.run(post(valid), { signal: deadline.signal });
  await until(() => s.github.count('GET', '/issues') === 1, 'the count');
  const list = s.github.calls.find((c) => c.path === '/issues');
  assert.equal(list.signal, deadline.signal);
  assert.equal(list.cancelled, false);
  deadline.abort();
  assert.equal((await pending).status, 502);
  assert.equal(list.cancelled, true);
});

test('deadline: a creation that never answers is a 502 and is not repeated', async () => {
  const s = setup({ routes: { 'GET /issues': () => [200, []], 'POST /issues': never } });
  const res = await abortedWhen(s, post(valid), () => s.github.count('POST', '/issues') === 1);
  assert.equal(res.status, 502);
  assert.equal(s.github.count('POST', '/issues'), 1);
  assert.equal(JSON.parse(s.logs[0]).step, 'create');
});

test('deadline: GitHub answering its headers but never finishing its body', async () => {
  const stalled = () => new Response(new ReadableStream({ start() {} }), { status: 200 });
  const s = setup({ routes: { 'GET /issues': stalled } });
  const res = await abortedWhen(s, post(valid), () => s.github.count('GET', '/issues') === 1);
  assert.equal(res.status, 502);
});

test('deadline: a request body that never finishes is a JSON 502', async () => {
  const s = setup();
  let pulled = false;
  const body = new ReadableStream({
    pull(controller) {
      if (!pulled) controller.enqueue(new TextEncoder().encode('{"kind":"bug",'));
      pulled = true;
      return never();
    },
  });
  const req = new Request('https://relay.test/api/feedback', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body,
    duplex: 'half',
  });
  const res = await abortedWhen(s, req, () => pulled);
  assert.equal(res.status, 502);
  assert.equal(res.body.ok, false);
  assert.equal(s.github.calls.length, 0);
});

test('deadline: running out during label recovery is the timeout 502, with no unlabelled attempt', async () => {
  const s = setup({
    routes: {
      'GET /issues': () => [200, []],
      'POST /labels': never,
      'POST /issues': () => [422, LABEL_422],
    },
  });
  const res = await abortedWhen(s, post(valid), () => s.github.count('POST', '/labels') === 1);
  assert.equal(res.status, 502);
  assert.equal(res.body.error, 'The report could not be sent in time. Please try again later.');
  assert.equal(s.github.count('POST', '/issues'), 1);
  assert.equal(s.github.count('POST', '/labels'), 1);
});

test('deadline: a report waiting its turn times out without blocking the queue', async () => {
  const repo = fakeRepo();
  const clock = makeClock();
  let stall = true;
  const routes = {
    'GET /issues': (body, call) => (stall ? never() : repo.list(body, call)),
    'POST /issues': repo.create(clock),
  };
  const s = setup({ repo, routes, clock });
  const deadlineA = new AbortController();
  const deadlineB = new AbortController();
  const a = s.run(from(1), { signal: deadlineA.signal });
  const b = s.run(from(2), { signal: deadlineB.signal });
  await until(() => s.github.count('GET', '/issues') === 1, 'the first count');
  deadlineB.abort();
  assert.equal((await b).status, 502);
  // B left while waiting: it never asked GitHub.
  assert.equal(s.github.count('GET', '/issues'), 1);
  deadlineA.abort();
  assert.equal((await a).status, 502);
  stall = false;
  assert.equal((await s.run(from(3))).status, 201);
});

test('deadline: a report that runs out of time while waiting its turn is logged at step queue', async () => {
  const s = setup({ routes: { 'GET /issues': never } });
  const deadlineA = new AbortController();
  const deadlineB = new AbortController();
  const a = s.run(from(1), { signal: deadlineA.signal });
  const b = s.run(from(2), { signal: deadlineB.signal });
  await until(() => s.github.count('GET', '/issues') === 1, 'the first count');
  deadlineB.abort();
  const resB = await read(await b);
  assert.equal(resB.status, 502);
  assert.equal(resB.body.error, 'The report could not be sent in time. Please try again later.');
  assert.deepEqual([JSON.parse(s.logs[0]).outcome, JSON.parse(s.logs[0]).step], ['timeout', 'queue']);
  deadlineA.abort();
  await a;
  assert.deepEqual([JSON.parse(s.logs[1]).outcome, JSON.parse(s.logs[1]).step], ['timeout', 'count']);
});

test('deadline: a real short timeout ends a request whose GitHub never answers', LIMIT, async () => {
  const s = setup({ routes: { 'GET /issues': never } });
  const res = await read(await s.run(post(valid), { signal: AbortSignal.timeout(50) }));
  assert.equal(res.status, 502);
  assert.equal(JSON.parse(s.logs[0]).outcome, 'timeout');
});

// ---------------------------------------------------------------- errors and logs

test('500 without details on an unexpected error', async () => {
  const { run, deps } = setup();
  deps.limiter = {
    check() {
      throw new Error('secret internal detail');
    },
  };
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 500);
  assert.ok(!res.text.includes('secret internal detail'));
  assert.ok(!res.text.includes('at '));
});

test('logs one line per request, without the text or the full IP', async () => {
  const { run, logs } = setup();
  await run(post({ kind: 'feedback', text: 'my secret words', app: { gpu: 'RTX' } }));
  await run(post({ kind: 'oops', text: 'other secret words' }));
  await run(new Request('https://relay.test/api/feedback', { method: 'GET', headers: { 'x-real-ip': '203.0.113.7' } }));
  assert.equal(logs.length, 3);
  for (const line of logs) {
    assert.ok(!line.includes('secret words'));
    assert.ok(!line.includes('203.0.113.7'));
    assert.ok(!line.includes('\n'));
    const entry = JSON.parse(line);
    assert.equal(entry.ip, '203.0.113.0/24');
  }
  const first = JSON.parse(logs[0]);
  assert.equal(first.outcome, 'created');
  assert.equal(first.kind, 'feedback');
  assert.equal(first.chars, 15);
  assert.equal(first.issue, 1000);
});
