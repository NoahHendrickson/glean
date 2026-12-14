// The few GitHub REST calls the relay makes. fetch, the request's deadline
// signal and the per-instance login cache are passed in so tests can replace
// them; nothing here reads the environment.

import { untilDeadline, DeadlineExceeded } from './deadline.js';
import { MARKER, LABELS } from './format.js';

const API = 'https://api.github.com';

const PER_PAGE = 100;
// At most this many pages are read when counting. They hold only issues and
// pull requests created today by the token's own account (the list is asked
// with creator); past 500 of those the count fails closed (502, count_failed).
const MAX_PAGES = 5;

export function isValidRepo(repo) {
  return typeof repo === 'string' && /^[A-Za-z0-9_.-]{1,100}\/[A-Za-z0-9_.-]{1,100}$/.test(repo);
}

// True when a 422 from creating an issue is clearly about its labels.
function isLabelError(data) {
  if (!Array.isArray(data?.errors)) return false;
  return data.errors.some((e) => e?.resource === 'Label' || e?.field === 'labels' || e?.field === 'label');
}

// True when a 422 from creating a label says that label exists already.
function isAlreadyExists(data) {
  if (!Array.isArray(data?.errors)) return false;
  return data.errors.some((e) => e?.resource === 'Label' && e?.code === 'already_exists');
}

// logins: a Map from token to the login of its account, kept per instance.
export function createGitHubClient({ token, repo, fetch, signal, logins }) {
  const [owner, name] = repo.split('/');
  const repoApi = `${API}/repos/${encodeURIComponent(owner)}/${encodeURIComponent(name)}`;

  // Returns { status, data }. Throws DeadlineExceeded when the request's
  // deadline has passed (before or during the call), an Error on any other
  // failure to get an answer.
  async function call(method, url, body) {
    if (signal.aborted) throw new DeadlineExceeded();
    try {
      const response = await untilDeadline(
        fetch(url, {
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

  // The login of the token's own account, asked once per instance.
  async function ownLogin() {
    const known = logins.get(token);
    if (known) return known;
    const { status, data } = await call('GET', `${API}/user`);
    const login = data?.login;
    if (status !== 200 || typeof login !== 'string' || !/^[A-Za-z0-9-]{1,39}$/.test(login)) {
      throw new Error("The token's account could not be read.");
    }
    logins.set(token, login);
    return login;
  }

  // How many issues the relay created at or after sinceMs: created by the
  // token's own account and with the marker at the start of their body, so
  // issues that other people open with the marker do not count. Pull requests
  // are left out. Stops early once atLeast is reached, since the caller only
  // needs to know that. Throws (DeadlineExceeded, or an Error) when it cannot
  // be sure of the number.
  async function countRelayIssuesSince(sinceMs, atLeast) {
    const login = await ownLogin();
    // GitHub's since means "updated after", so ask from a second earlier and
    // apply the inclusive cutoff on created_at here.
    const since = encodeURIComponent(new Date(sinceMs - 1000).toISOString());
    const creator = encodeURIComponent(login);
    let count = 0;
    for (let page = 1; page <= MAX_PAGES; page++) {
      // since filters by last update, a superset of "created since"; sorting
      // by creation, newest first, means the first older issue ends the search.
      const { status, data } = await call(
        'GET',
        `${repoApi}/issues?state=all&creator=${creator}&since=${since}&sort=created&direction=desc&per_page=${PER_PAGE}&page=${page}`,
      );
      if (status !== 200 || !Array.isArray(data)) throw new Error("The day's issues could not be counted.");
      for (const item of data) {
        const created = Date.parse(item?.created_at);
        if (!Number.isFinite(created)) throw new Error("The day's issues could not be counted.");
        if (created < sinceMs) return count;
        if (item.pull_request) continue;
        if (String(item.user?.login).toLowerCase() !== login.toLowerCase()) continue;
        if (typeof item.body === 'string' && item.body.startsWith(MARKER)) count++;
      }
      if (count >= atLeast || data.length < PER_PAGE) return count;
    }
    throw new Error("The day's issues could not be counted.");
  }

  // Labels are optional: true only if every label was created or is reported
  // as already existing. Anything else means "labels unavailable".
  async function ensureLabels(labels) {
    for (const label of labels) {
      let result;
      try {
        result = await call('POST', `${repoApi}/labels`, { name: label, ...LABELS[label] });
      } catch (err) {
        if (err instanceof DeadlineExceeded) throw err;
        return false;
      }
      const ok = result.status === 201 || (result.status === 422 && isAlreadyExists(result.data));
      if (!ok) return false;
    }
    return true;
  }

  // Creates the issue.
  // - A 422 that is clearly about labels: create the labels and try again
  //   with them; if the labels are unavailable or GitHub still rejects them,
  //   create the issue without labels. Each retry follows a definite refusal,
  //   and none is attempted once the deadline has passed.
  // - Any other refusal: { ok: false, status }.
  // - Success: { ok: true, number, url, labelled }. When GitHub's 201 has no
  //   usable issue number the issue exists all the same: { ok: true, labelled }
  //   with no number or url.
  // Throws (DeadlineExceeded, or an Error) when a creation's outcome is
  // unknown; such a creation is never repeated.
  async function createIssue({ title, body, labels }) {
    const attempt = (withLabels) =>
      call('POST', `${repoApi}/issues`, withLabels ? { title, body, labels } : { title, body });

    let result = await attempt(true);
    let usedLabels = true;
    if (result.status === 422 && isLabelError(result.data)) {
      if (await ensureLabels(labels)) result = await attempt(true);
      if (result.status === 422 && isLabelError(result.data)) {
        result = await attempt(false);
        usedLabels = false;
      }
    }

    if (result.status !== 201) return { ok: false, status: result.status };
    const applied = (Array.isArray(result.data?.labels) ? result.data.labels : []).map((l) =>
      typeof l === 'string' ? l : l?.name,
    );
    const labelled = usedLabels && labels.every((l) => applied.includes(l));
    const number = result.data?.number;
    if (!Number.isSafeInteger(number) || number <= 0) return { ok: true, labelled };

    // Built, never taken from GitHub's answer, so nothing raw reaches the caller.
    const url = `https://github.com/${owner}/${name}/issues/${number}`;
    return { ok: true, number, url, labelled };
  }

  return { countRelayIssuesSince, createIssue };
}
