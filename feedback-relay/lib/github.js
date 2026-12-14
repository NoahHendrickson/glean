// The few GitHub REST calls the relay makes. fetch is passed in so tests can
// replace it; nothing here reads the environment.

const API = 'https://api.github.com';

const LABELS = {
  'from-app': { color: '5319e7', description: 'Sent from the in-app bug button' },
  bug: { color: 'd73a4a', description: "Something isn't working" },
  feedback: { color: '0e8a16', description: 'Feedback sent from the app' },
};

export class GitHubUnreachable extends Error {}

export function isValidRepo(repo) {
  return typeof repo === 'string' && /^[A-Za-z0-9_.-]{1,100}\/[A-Za-z0-9_.-]{1,100}$/.test(repo);
}

export function createGitHubClient({ token, repo, fetch, timeoutMs = 8000 }) {
  const [owner, name] = repo.split('/');
  const base = `${API}/repos/${encodeURIComponent(owner)}/${encodeURIComponent(name)}`;

  async function call(method, path, body) {
    let response;
    try {
      response = await fetch(base + path, {
        method,
        headers: {
          Accept: 'application/vnd.github+json',
          Authorization: `Bearer ${token}`,
          'X-GitHub-Api-Version': '2022-11-28',
          'User-Agent': 'reverie-feedback-relay',
          ...(body ? { 'Content-Type': 'application/json' } : {}),
        },
        body: body ? JSON.stringify(body) : undefined,
        signal: AbortSignal.timeout(timeoutMs),
      });
    } catch {
      throw new GitHubUnreachable();
    }
    let data = null;
    try {
      data = await response.json();
    } catch {
      data = null;
    }
    return { status: response.status, data };
  }

  // How many issues labelled from-app were created at or after sinceMs.
  // Reads the newest 100, which is enough while the daily cap is at most 100.
  // Returns null when GitHub could not answer.
  async function countFromAppSince(sinceMs) {
    try {
      const { status, data } = await call(
        'GET',
        '/issues?labels=from-app&state=all&sort=created&direction=desc&per_page=100',
      );
      if (status !== 200 || !Array.isArray(data)) return null;
      return data.filter((issue) => Date.parse(issue?.created_at) >= sinceMs).length;
    } catch {
      return null;
    }
  }

  async function ensureLabels(labels) {
    for (const label of labels) {
      const spec = LABELS[label] ?? { color: 'ededed', description: '' };
      // 201 created, 422 already exists; anything else is left for the fallback.
      await call('POST', '/labels', { name: label, ...spec });
    }
  }

  // Creates the issue. If GitHub rejects the labels, creates them and tries
  // again, and if that still fails creates the issue without labels.
  // Returns { ok: true, number, url, labelled } or { ok: false, status }.
  // Throws GitHubUnreachable on network errors and timeouts.
  async function createIssue({ title, body, labels }) {
    let result = await call('POST', '/issues', { title, body, labels });
    if (result.status === 422 && labels.length > 0) {
      await ensureLabels(labels);
      result = await call('POST', '/issues', { title, body, labels });
      if (result.status === 422) {
        result = await call('POST', '/issues', { title, body });
      }
    }
    if (result.status === 201 && Number.isInteger(result.data?.number)) {
      const applied = (result.data.labels ?? []).map((l) => (typeof l === 'string' ? l : l?.name));
      return {
        ok: true,
        number: result.data.number,
        url: String(result.data.html_url ?? ''),
        labelled: labels.every((l) => applied.includes(l)),
      };
    }
    return { ok: false, status: result.status };
  }

  return { countFromAppSince, createIssue };
}
