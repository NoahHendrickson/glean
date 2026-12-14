// Shared test setup. Replaces the global fetch with one that throws, so no
// test can reach the real GitHub API even by mistake.

globalThis.fetch = () => {
  throw new Error('Tests must not use the real network. Pass a mock fetch.');
};

// A fake GitHub. routes: { 'POST /issues': (body, call) => [status, data], ... }
// Paths are matched without the /repos/<owner>/<name> prefix and query string.
export function mockGitHub(routes = {}) {
  const calls = [];
  const fetch = async (url, init = {}) => {
    const u = new URL(url);
    if (u.origin !== 'https://api.github.com') throw new Error(`Unexpected host ${u.origin}`);
    const match = u.pathname.match(/^\/repos\/[^/]+\/[^/]+(\/.*)$/);
    const path = match ? match[1] : u.pathname;
    const method = init.method ?? 'GET';
    const body = init.body ? JSON.parse(init.body) : undefined;
    const call = { method, path, query: u.search, body, headers: init.headers };
    calls.push(call);
    const route = routes[`${method} ${path}`];
    if (!route) return new Response(JSON.stringify({ message: 'Not Found' }), { status: 404 });
    const [status, data] = await route(body, call, calls);
    return new Response(data === undefined ? null : JSON.stringify(data), { status });
  };
  return { fetch, calls };
}

export function issueResponse(number, labels = []) {
  return {
    number,
    html_url: `https://github.com/NoahHendrickson/glean/issues/${number}`,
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
