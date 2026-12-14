import { mockGitHub, fakeRepo, relayIssue, otherIssue, issueResponse, post, sleep, MARKER } from './helpers.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { handleRequest } from '../lib/relay.js';
import { RateLimiter } from '../lib/ratelimit.js';
import { DailyGate } from '../lib/daily.js';

const NOW = Date.UTC(2026, 11, 14, 12, 0, 0);
const DAY = 24 * 60 * 60 * 1000;
const TOKEN = 'test-token-not-real';
const LIMIT = { timeout: 5000 };

function makeClock(start = NOW) {
  let t = start;
  const now = () => t;
  now.set = (v) => {
    t = v;
  };
  now.advance = (ms) => {
    t += ms;
  };
  return now;
}

function setup({ env, routes, repo, perIp = 5, cap = 50, clock = makeClock(), deadlineMs = 2000 } = {}) {
  const fake = repo ?? fakeRepo();
  const github = mockGitHub(
    routes ?? {
      'GET /issues': fake.list,
      'POST /issues': fake.create(clock),
    },
  );
  const logs = [];
  const deps = {
    env: env ?? { GITHUB_TOKEN: TOKEN, DAILY_CAP: String(cap) },
    fetch: github.fetch,
    limiter: new RateLimiter({ perIpLimit: perIp, now: clock }),
    daily: new DailyGate({ cap, now: clock }),
    now: clock,
    log: (line) => logs.push(line),
    deadlineMs,
  };
  return { deps, github, logs, fake, clock, run: (req) => handleRequest(req, deps) };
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
  assert.deepEqual(res.body, { ok: true, number: 1000, url: 'https://github.com/NoahHendrickson/glean/issues/1000' });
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
  assert.ok(b.github.calls.length > 0);
  assert.ok(b.github.calls.every((c) => c.url.startsWith('https://api.github.com/repos/someone/reverie/')));

  const c = setup();
  await c.run(post(valid));
  assert.ok(c.github.calls.every((call) => call.url.startsWith('https://api.github.com/repos/NoahHendrickson/glean/')));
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

// ---------------------------------------------------------------- daily cap (findings 1, 2, 3, 4, 8)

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

test('daily cap: a definite creation failure gives the reservation back', async () => {
  const repo = fakeRepo(Array.from({ length: 49 }, (_, i) => relayIssue(todayAt(1) + i)));
  const clock = makeClock();
  let fail = true;
  const routes = {
    'GET /issues': repo.list,
    'POST /issues': (body) => {
      if (fail) {
        fail = false;
        return [503, { message: 'Service Unavailable' }];
      }
      return repo.create(clock)(body);
    },
  };
  const s = setup({ repo, routes, clock, cap: 50 });
  assert.equal((await s.run(from(1))).status, 502);
  assert.equal((await s.run(from(2))).status, 201);
  assert.equal(s.github.count('POST', '/issues'), 2);
  assert.equal((await s.run(from(3))).status, 429);
});

test('daily cap: an uncertain creation keeps its reservation for a while', async () => {
  const repo = fakeRepo(Array.from({ length: 49 }, (_, i) => relayIssue(todayAt(1) + i)));
  const clock = makeClock();
  let drop = true;
  const routes = {
    'GET /issues': repo.list,
    'POST /issues': (body) => {
      if (drop) {
        drop = false;
        throw new TypeError('socket hang up');
      }
      return repo.create(clock)(body);
    },
  };
  const s = setup({ repo, routes, clock, cap: 50 });
  assert.equal((await s.run(from(1))).status, 502);
  // The dropped request may have created an issue that the list does not show yet.
  assert.equal((await s.run(from(2))).status, 429);
  clock.advance(2 * 60 * 1000);
  assert.equal((await s.run(from(3))).status, 201);
});

test('daily cap: a count that comes back after midnight is asked again for the new day', async () => {
  const clock = makeClock(Date.UTC(2026, 11, 14, 23, 59, 59, 900));
  const yesterday = Date.UTC(2026, 11, 14, 12, 0, 0);
  const repo = fakeRepo(Array.from({ length: 50 }, (_, i) => relayIssue(yesterday + i)));
  let first = true;
  const routes = {
    'GET /issues': async (body, call) => {
      const out = repo.list(body, call);
      if (first) {
        first = false;
        clock.set(Date.UTC(2026, 11, 15, 0, 0, 0, 100));
      }
      return out;
    },
    'POST /issues': repo.create(clock),
  };
  const s = setup({ repo, routes, clock, cap: 50 });
  const res = await read(await s.run(from(1)));
  assert.equal(res.status, 201);
  // Yesterday's 50 did not carry over into the new day.
  assert.equal((await s.run(from(2))).status, 201);
});

test('daily cap: two requests at once at 49 of 50 give exactly one issue', async () => {
  const repo = fakeRepo(Array.from({ length: 49 }, (_, i) => relayIssue(todayAt(1) + i)));
  const clock = makeClock();
  const routes = {
    'GET /issues': async (body, call) => {
      await sleep(20);
      return repo.list(body, call);
    },
    'POST /issues': async (body) => {
      await sleep(20);
      return repo.create(clock)(body);
    },
  };
  const s = setup({ repo, routes, clock, cap: 50 });
  const statuses = (await Promise.all([s.run(from(1)), s.run(from(2)), s.run(from(3))])).map((r) => r.status);
  assert.deepEqual(statuses.sort(), [201, 429, 429]);
  assert.equal(s.github.count('POST', '/issues'), 1);
});

// ---------------------------------------------------------------- creating the issue (findings 5, 6, 12)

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

test('201 without html_url, or with a URL that is not on github.com: the URL is built from the repo', async () => {
  for (const data of [{ number: 15 }, { number: 15, html_url: 'http://evil.example/x' }, { number: 15, html_url: 7 }]) {
    const { run } = setup({ routes: { 'GET /issues': () => [200, []], 'POST /issues': () => [201, data] } });
    const res = await read(await run(post(valid)));
    assert.equal(res.status, 201);
    assert.deepEqual(res.body, { ok: true, number: 15, url: 'https://github.com/NoahHendrickson/glean/issues/15' });
  }
});

test('201 without a positive whole issue number is a 502, and the write is not repeated', async () => {
  for (const data of [{}, { number: 0 }, { number: -3 }, { number: 1.5 }, { number: '15' }, null]) {
    const { run, github } = setup({ routes: { 'GET /issues': () => [200, []], 'POST /issues': () => [201, data] } });
    const res = await read(await run(post(valid)));
    assert.equal(res.status, 502, JSON.stringify(data));
    assert.equal(github.count('POST', '/issues'), 1);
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

// ---------------------------------------------------------------- one deadline (finding 7)

function slowly(ms, out) {
  return async () => {
    await sleep(ms);
    return out;
  };
}

async function timed(promise) {
  const start = Date.now();
  const res = await read(await promise);
  return { ...res, ms: Date.now() - start };
}

test('deadline: a slow count is a JSON 502 in time, and nothing is created', LIMIT, async () => {
  const { run, github, logs } = setup({
    deadlineMs: 100,
    routes: { 'GET /issues': slowly(1500, [200, []]), 'POST /issues': () => [201, issueResponse(1)] },
  });
  const res = await timed(run(post(valid)));
  assert.equal(res.status, 502);
  assert.equal(res.body.ok, false);
  assert.ok(res.ms < 1000, `took ${res.ms} ms`);
  assert.equal(github.count('POST', '/issues'), 0);
  assert.equal(JSON.parse(logs[0]).outcome, 'timeout');
});

test('deadline: a slow creation is a 502 in time and is not repeated', LIMIT, async () => {
  const { run, github } = setup({
    deadlineMs: 100,
    routes: { 'GET /issues': () => [200, []], 'POST /issues': slowly(1500, [201, issueResponse(1)]) },
  });
  const res = await timed(run(post(valid)));
  assert.equal(res.status, 502);
  assert.ok(res.ms < 1000, `took ${res.ms} ms`);
  assert.equal(github.count('POST', '/issues'), 1);
});

test('deadline: the whole request shares one budget across several GitHub calls', LIMIT, async () => {
  // Each call alone is well inside the budget; together they are not.
  const { run } = setup({
    deadlineMs: 150,
    routes: {
      'GET /issues': slowly(60, [200, []]),
      'POST /labels': slowly(60, [201, {}]),
      'POST /issues': async (body) => {
        await sleep(60);
        return body.labels ? [422, LABEL_422] : [201, issueResponse(3)];
      },
    },
  });
  const res = await timed(run(post(valid)));
  assert.equal(res.status, 502);
  assert.ok(res.ms < 400, `took ${res.ms} ms`);
});

test('deadline: GitHub answering its headers but never finishing its body', LIMIT, async () => {
  const stalled = () => new Response(new ReadableStream({ start() {} }), { status: 200 });
  const { run } = setup({ deadlineMs: 100, routes: { 'GET /issues': stalled } });
  const res = await timed(run(post(valid)));
  assert.equal(res.status, 502);
  assert.ok(res.ms < 1000, `took ${res.ms} ms`);
});

test('deadline: a request body that never finishes is a JSON 502 in time', LIMIT, async () => {
  const { run, github } = setup({ deadlineMs: 100 });
  const body = new ReadableStream({
    start(controller) {
      controller.enqueue(new TextEncoder().encode('{"kind":"bug",'));
    },
  });
  const req = new Request('https://relay.test/api/feedback', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body,
    duplex: 'half',
  });
  const res = await timed(run(req));
  assert.equal(res.status, 502);
  assert.equal(res.body.ok, false);
  assert.ok(res.ms < 1000, `took ${res.ms} ms`);
  assert.equal(github.calls.length, 0);
});

test('deadline: requests waiting their turn time out too, and the queue keeps moving afterwards', LIMIT, async () => {
  // GitHub stalls for the first 300 ms, longer than the 100 ms budget.
  const stallUntil = Date.now() + 300;
  const repo = fakeRepo();
  const clock = makeClock();
  const routes = {
    'GET /issues': async (body, call) => {
      if (Date.now() < stallUntil) await sleep(1500);
      return repo.list(body, call);
    },
    'POST /issues': repo.create(clock),
  };
  const s = setup({ repo, routes, clock, deadlineMs: 100 });
  const [a, b] = await Promise.all([timed(s.run(from(1))), timed(s.run(from(2)))]);
  assert.equal(a.status, 502);
  assert.equal(b.status, 502);
  assert.ok(a.ms < 1000 && b.ms < 1000, `took ${a.ms} and ${b.ms} ms`);
  // The stalled calls are still running in the background, but they no
  // longer hold the queue: the next request goes through.
  await sleep(400);
  const c = await timed(s.run(from(3)));
  assert.equal(c.status, 201);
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
