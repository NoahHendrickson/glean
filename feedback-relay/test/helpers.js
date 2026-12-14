// Shared test setup. Replaces the global fetch with one that throws, so no
// test can reach the real GitHub API even by mistake.

globalThis.fetch = () => {
  throw new Error('Tests must not use the real network. Pass a mock fetch.');
};

export const MARKER = '<!-- reverie-feedback-relay -->';

// The login of the account the test token belongs to.
export const OWNER = 'relay-owner';

export const NOON = Date.UTC(2026, 11, 14, 12, 0, 0);

// A clock for tests: call it for the time, set() or advance() it.
export function makeClock(start = NOON) {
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

// A promise the test settles by hand.
export function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

// A promise that never settles: a GitHub that never answers.
export const never = () => new Promise(() => {});

// Lets pending work run until check() is true (no timers involved).
export async function until(check, what = 'the condition') {
  for (let i = 0; i < 1000; i++) {
    if (check()) return;
    await new Promise((resolve) => setImmediate(resolve));
  }
  throw new Error(`Gave up waiting for ${what}.`);
}

// A fake GitHub. routes: { 'POST /issues': (body, call, calls) => [status, data], ... }
// A route may also return a Response, or throw to simulate a network error.
// Paths are matched without the /repos/<owner>/<name> prefix and query string.
// GET /user answers with OWNER unless a test gives its own route.
// Like real fetch, it honours init.signal: an abort rejects the call with an
// AbortError, and the call is marked cancelled. Each call records its signal.
export function mockGitHub(givenRoutes = {}) {
  const routes = { 'GET /user': () => [200, { login: OWNER }], ...givenRoutes };
  const calls = [];
  const answer = async (call) => {
    const route = routes[`${call.method} ${call.path}`];
    if (!route) return new Response(JSON.stringify({ message: 'Not Found' }), { status: 404 });
    const out = await route(call.body, call, calls);
    if (out instanceof Response) return out;
    const [status, data] = out;
    return new Response(data === undefined ? null : JSON.stringify(data), { status });
  };
  const fetch = (url, init = {}) => {
    const u = new URL(url);
    if (u.origin !== 'https://api.github.com') return Promise.reject(new Error(`Unexpected host ${u.origin}`));
    const match = u.pathname.match(/^\/repos\/[^/]+\/[^/]+(\/.*)$/);
    const path = match ? match[1] : u.pathname;
    const method = init.method ?? 'GET';
    const body = init.body ? JSON.parse(init.body) : undefined;
    const { signal } = init;
    const call = { method, path, query: u.searchParams, url, body, headers: init.headers, signal, cancelled: false };
    calls.push(call);
    const aborted = () => {
      call.cancelled = true;
      return new DOMException('The operation was aborted.', 'AbortError');
    };
    if (signal?.aborted) return Promise.reject(aborted());
    const pending = answer(call);
    if (!signal) return pending;
    return new Promise((resolve, reject) => {
      const onAbort = () => reject(aborted());
      signal.addEventListener('abort', onAbort, { once: true });
      pending.then(
        (res) => {
          signal.removeEventListener('abort', onAbort);
          resolve(res);
        },
        (err) => {
          signal.removeEventListener('abort', onAbort);
          reject(err);
        },
      );
    });
  };
  return { fetch, calls, count: (method, path) => calls.filter((c) => c.method === method && c.path === path).length };
}

// A small model of a repository's issue list, as GET /issues serves it:
// filtered by `creator` and by `since` (updated strictly after it, as GitHub
// documents), sorted by creation time, newest first, paged with per_page and
// page. POST /issues adds to it, created by OWNER.
export function fakeRepo(initial = []) {
  const items = [...initial];
  let next = 1000;
  const list = (_body, call) => {
    const since = call.query.get('since');
    const creator = call.query.get('creator');
    const perPage = Number(call.query.get('per_page') ?? 30);
    const page = Number(call.query.get('page') ?? 1);
    const visible = items
      .filter((i) => !since || Date.parse(i.updated_at ?? i.created_at) > Date.parse(since))
      .filter((i) => !creator || i.user?.login === creator)
      .sort((a, b) => Date.parse(b.created_at) - Date.parse(a.created_at));
    return [200, visible.slice((page - 1) * perPage, page * perPage)];
  };
  const create = (now) => (body) => {
    const number = next++;
    const created_at = new Date(now()).toISOString();
    items.push({
      number,
      created_at,
      updated_at: created_at,
      user: { login: OWNER },
      body: body.body,
      labels: (body.labels ?? []).map((name) => ({ name })),
    });
    return [201, issueResponse(number, body.labels ?? [])];
  };
  return { items, list, create };
}

export function relayIssue(createdMs, extra = {}) {
  const at = new Date(createdMs).toISOString();
  return { created_at: at, updated_at: at, user: { login: OWNER }, body: `${MARKER}\n\`\`\`text\nreport\n\`\`\``, ...extra };
}

export function otherIssue(createdMs, extra = {}) {
  const at = new Date(createdMs).toISOString();
  return { created_at: at, updated_at: at, user: { login: OWNER }, body: 'Written by hand.', ...extra };
}

export function issueResponse(number, labels = []) {
  return {
    number,
    html_url: `https://github.com/NoahHendrickson/reverie/issues/${number}`,
    labels: labels.map((name) => ({ name })),
  };
}

export function post(body, { headers = {}, raw } = {}) {
  return new Request('https://relay.test/api/feedback', {
    method: 'POST',
    headers: { 'content-type': 'application/json', 'x-real-ip': '203.0.113.7', ...headers },
    body: raw ?? JSON.stringify(body),
  });
}
