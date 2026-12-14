// The few GitHub REST calls the relay makes. fetch and the request's deadline
// signal are passed in so tests can replace them; nothing here reads the
// environment.

import { untilDeadline, DeadlineExceeded } from './deadline.js';
import { MARKER, LABELS } from './format.js';

const API = 'https://api.github.com';

const PER_PAGE = 100;
// At most this many pages of today's issues are read to find the relay's own.
// A day with more issues than that (500) is not counted; the relay refuses.
const MAX_PAGES = 5;

export function isValidRepo(repo) {
  return typeof repo === 'string' && /^[A-Za-z0-9_.-]{1,100}\/[A-Za-z0-9_.-]{1,100}$/.test(repo);
}

// True when a 422 from creating an issue is clearly about its labels.
function isLabelError(data) {
  if (!Array.isArray(data?.errors)) return false;
  return data.errors.some((e) => e?.resource === 'Label' || e?.field === 'labels' || e?.field === 'label');
}

export function createGitHubClient({ token, repo, fetch, signal }) {
  const [owner, name] = repo.split('/');
  const base = `${API}/repos/${encodeURIComponent(owner)}/${encodeURIComponent(name)}`;

  // Returns { status, data }. Throws DeadlineExceeded when the request's
  // deadline passes, an Error on any other failure to get an answer.
  async function call(method, path, body) {
    try {
      const response = await untilDeadline(
        fetch(base + path, {
          method,
          headers: {
            Accept: 'application/vnd.github+json',
            Authorization: `Bearer ${token}`,
            'X-GitHub-Api-Version': '2022-11-28',
            'User-Agent': 'reverie-feedback-relay',
            ...(body ? { 'Content-Type': 'application/json' } : {}),
          },
          body: body ? JSON.stringify(body) : undefined,
          signal,
        }),
        signal,
      );
      const text = await untilDeadline(response.text(), signal);
      let data = null;
      try {
        data = JSON.parse(text);
      } catch {
        data = null;
      }
      return { status: response.status, data };
    } catch (err) {
      if (err instanceof DeadlineExceeded || signal.aborted) throw new DeadlineExceeded();
      throw new Error('GitHub could not be reached.');
    }
  }

  // How many issues the relay created at or after sinceMs, found by the
  // marker at the start of their body. Pull requests are left out. Stops
  // early once atLeast is reached, since the caller only needs to know that.
  // Throws (DeadlineExceeded, or an Error) when it cannot be sure of the number.
  async function countRelayIssuesSince(sinceMs, atLeast) {
    const since = encodeURIComponent(new Date(sinceMs).toISOString());
    let count = 0;
    for (let page = 1; page <= MAX_PAGES; page++) {
      // since filters by last update, a superset of "created since"; sorting
      // by creation, newest first, means the first older issue ends the search.
      const { status, data } = await call(
        'GET',
        `/issues?state=all&since=${since}&sort=created&direction=desc&per_page=${PER_PAGE}&page=${page}`,
      );
      if (status !== 200 || !Array.isArray(data)) throw new Error('The day\'s issues could not be counted.');
      for (const item of data) {
        const created = Date.parse(item?.created_at);
        if (!Number.isFinite(created)) throw new Error('The day\'s issues could not be counted.');
        if (created < sinceMs) return count;
        if (item.pull_request) continue;
        if (typeof item.body === 'string' && item.body.startsWith(MARKER)) count++;
      }
      if (count >= atLeast || data.length < PER_PAGE) return count;
    }
    throw new Error('The day\'s issues could not be counted.');
  }

  // Labels are optional: true only if every label now exists.
  async function ensureLabels(labels) {
    try {
      for (const label of labels) {
        const { status } = await call('POST', '/labels', { name: label, ...LABELS[label] });
        if (status !== 201 && status !== 422) return false; // 422: it exists already
      }
      return true;
    } catch {
      return false;
    }
  }

  // Creates the issue.
  // - A 422 that is clearly about labels: create the labels and try again
  //   with them; if creating them fails or GitHub still rejects them, create
  //   the issue without labels. Each retry follows a definite refusal.
  // - Any other refusal: { ok: false, status, uncertain: false }.
  // - A 201 without a usable issue number: { ok: false, status: 201, uncertain: true }.
  // - Success: { ok: true, number, url, labelled }.
  // Throws (DeadlineExceeded, or an Error) when a creation's outcome is
  // unknown; such a creation is never repeated.
  async function createIssue({ title, body, labels }) {
    const attempt = (withLabels) => call('POST', '/issues', withLabels ? { title, body, labels } : { title, body });

    let result = await attempt(true);
    let usedLabels = true;
    if (result.status === 422 && isLabelError(result.data)) {
      if (await ensureLabels(labels)) result = await attempt(true);
      if (result.status === 422 && isLabelError(result.data)) {
        result = await attempt(false);
        usedLabels = false;
      }
    }

    if (result.status !== 201) return { ok: false, status: result.status, uncertain: false };
    const number = result.data?.number;
    if (!Number.isSafeInteger(number) || number <= 0) return { ok: false, status: 201, uncertain: true };

    const given = result.data.html_url;
    const url =
      typeof given === 'string' && given.startsWith('https://github.com/')
        ? given
        : `https://github.com/${owner}/${name}/issues/${number}`;
    const applied = (Array.isArray(result.data.labels) ? result.data.labels : []).map((l) =>
      typeof l === 'string' ? l : l?.name,
    );
    return { ok: true, number, url, labelled: usedLabels && labels.every((l) => applied.includes(l)) };
  }

  return { countRelayIssuesSince, createIssue };
}
