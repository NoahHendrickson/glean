import { mockGitHub, issueResponse, post } from './helpers.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { handleRequest } from '../lib/relay.js';
import { RateLimiter } from '../lib/ratelimit.js';

const NOW = Date.UTC(2026, 11, 14, 12, 0, 0);
const TOKEN = 'test-token-not-real';

function setup({ env = { GITHUB_TOKEN: TOKEN }, routes, limiter } = {}) {
  const github = mockGitHub(
    routes ?? {
      'GET /issues': () => [200, []],
      'POST /issues': (body) => [201, issueResponse(42, body.labels ?? [])],
    },
  );
  const logs = [];
  const deps = {
    env,
    fetch: github.fetch,
    limiter: limiter ?? new RateLimiter({ perIpLimit: 5, dailyCap: 50, now: () => NOW }),
    now: () => NOW,
    log: (line) => logs.push(line),
  };
  return { deps, github, logs, run: (req) => handleRequest(req, deps) };
}

async function read(res) {
  const text = await res.text();
  return { status: res.status, headers: res.headers, body: text ? JSON.parse(text) : null, text };
}

const valid = { kind: 'bug', text: 'Replay stops after an hour\nSteps: record for an hour.', app: { version: '0.4.6' } };

test('creates an issue and answers 201 with its number and URL', async () => {
  const { run, github } = setup();
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 201);
  assert.deepEqual(res.body, { ok: true, number: 42, url: 'https://github.com/NoahHendrickson/glean/issues/42' });
  assert.match(res.headers.get('content-type'), /application\/json/);

  const create = github.calls.find((c) => c.method === 'POST' && c.path === '/issues');
  assert.equal(create.body.title, 'Bug: Replay stops after an hour');
  assert.deepEqual(create.body.labels, ['from-app', 'bug']);
  assert.match(create.body.body, /Replay stops after an hour/);
  assert.match(create.body.body, /Version   0\.4\.6/);
  assert.equal(create.headers.Authorization, `Bearer ${TOKEN}`);
});

test('uses GITHUB_REPO when set and the default otherwise', async () => {
  const seen = [];
  const b = setup({ env: { GITHUB_TOKEN: TOKEN, GITHUB_REPO: 'someone/reverie' } });
  const wrapped = b.deps.fetch;
  b.deps.fetch = (url, init) => {
    seen.push(url);
    return wrapped(url, init);
  };
  await b.run(post(valid));
  assert.ok(seen.length > 0 && seen.every((u) => u.startsWith('https://api.github.com/repos/someone/reverie/')));

  const seenDefault = [];
  const c = setup();
  const wrappedC = c.deps.fetch;
  c.deps.fetch = (url, init) => {
    seenDefault.push(url);
    return wrappedC(url, init);
  };
  await c.run(post(valid));
  assert.ok(seenDefault.every((u) => u.startsWith('https://api.github.com/repos/NoahHendrickson/glean/')));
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
  const limiter = new RateLimiter({ perIpLimit: 2, dailyCap: 50, now: () => NOW });
  const { run } = setup({ limiter });
  assert.equal((await run(post(valid))).status, 201);
  assert.equal((await run(post(valid))).status, 201);
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 429);
  assert.equal(res.body.ok, false);
  assert.equal(res.headers.get('retry-after'), '3600');
  // A different address is still served.
  assert.equal((await run(post(valid, { headers: { 'x-real-ip': '198.51.100.9' } }))).status, 201);
});

test('429 when GitHub already has the daily cap of from-app issues today', async () => {
  const today = new Date(NOW - 60 * 1000).toISOString();
  const yesterday = new Date(NOW - 24 * 60 * 60 * 1000).toISOString();
  const issues = [
    ...Array.from({ length: 3 }, () => ({ created_at: today })),
    ...Array.from({ length: 10 }, () => ({ created_at: yesterday })),
  ];
  let created = 0;
  const { run, deps } = setup({
    env: { GITHUB_TOKEN: TOKEN, DAILY_CAP: '3' },
    limiter: new RateLimiter({ perIpLimit: 5, dailyCap: 3, now: () => NOW }),
    routes: {
      'GET /issues': () => [200, issues],
      'POST /issues': () => {
        created++;
        return [201, issueResponse(1)];
      },
    },
  });
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 429);
  assert.equal(res.headers.get('retry-after'), String(12 * 3600));
  assert.equal(created, 0);
  // The limiter learned the count, so the next caller is refused without asking GitHub.
  assert.equal(deps.limiter.dailyFull(), true);
});

test('a failed daily count does not block the report', async () => {
  const { run } = setup({
    routes: {
      'GET /issues': () => [500, { message: 'oops' }],
      'POST /issues': () => [201, issueResponse(7)],
    },
  });
  assert.equal((await run(post(valid))).status, 201);
});

test('creates missing labels when GitHub rejects them, then retries', async () => {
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
        return attempts === 1 ? [422, { message: 'Validation Failed' }] : [201, issueResponse(9, body.labels)];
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
      'POST /labels': () => [403, { message: 'Forbidden' }],
      'POST /issues': (body) => {
        bodies.push(body);
        return body.labels ? [422, { message: 'Validation Failed' }] : [201, issueResponse(10)];
      },
    },
  });
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 201);
  assert.equal(res.body.number, 10);
  assert.equal(bodies.length, 3);
  assert.equal(bodies[2].labels, undefined);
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

test('502 when GitHub cannot be reached', async () => {
  const { run, deps } = setup();
  deps.fetch = async () => {
    throw new TypeError('fetch failed: getaddrinfo ENOTFOUND api.github.com');
  };
  const res = await read(await run(post(valid)));
  assert.equal(res.status, 502);
  assert.deepEqual(res.body, { ok: false, error: 'GitHub could not be reached. Please try again later.' });
});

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
  assert.equal(first.issue, 42);
});
