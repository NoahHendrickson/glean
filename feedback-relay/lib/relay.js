// The request handler, as a plain function from a web Request to a Response.
// Everything it needs from outside (configuration, fetch, clock, limits, log,
// deadline) is passed in, so tests can run it without the network.

import { validateReport, MAX_BODY_BYTES, charCount } from './validate.js';
import { buildTitle, buildBody, buildLabels } from './format.js';
import { clientIp, limitKey, logIp } from './ratelimit.js';
import { untilDeadline, DeadlineExceeded } from './deadline.js';
import { createGitHubClient, isValidRepo } from './github.js';

const DEFAULT_REPO = 'NoahHendrickson/reverie';
const MAX_DAILY_CAP = 100;
// The whole request must finish within this, comfortably under the function's
// maxDuration in vercel.json. api/feedback.js turns it into each request's signal.
export const REQUEST_DEADLINE_MS = 10_000;

function intFromEnv(value, fallback, min, max) {
  const n = Number.parseInt(value ?? '', 10);
  if (!Number.isFinite(n)) return fallback;
  return Math.min(max, Math.max(min, n));
}

export function readConfig(env) {
  return {
    token: (env.GITHUB_TOKEN ?? '').trim(),
    repo: (env.GITHUB_REPO ?? '').trim() || DEFAULT_REPO,
    perHour: intFromEnv(env.RATE_LIMIT_PER_HOUR, 5, 1, 1000),
    dailyCap: intFromEnv(env.DAILY_CAP, 50, 1, MAX_DAILY_CAP),
  };
}

const BASE_HEADERS = {
  'Content-Type': 'application/json; charset=utf-8',
  'Cache-Control': 'no-store',
  'X-Content-Type-Options': 'nosniff',
};

function json(status, body, extra = {}) {
  return new Response(JSON.stringify(body), { status, headers: { ...BASE_HEADERS, ...extra } });
}

function error(status, message, extra) {
  return json(status, { ok: false, error: message }, extra);
}

// Reads the body, giving up as soon as it passes limit bytes or the deadline
// passes. Returns a Uint8Array, or null when it is too large.
async function readLimited(request, limit, signal) {
  if (!request.body) return new Uint8Array(0);
  const reader = request.body.getReader();
  const chunks = [];
  let size = 0;
  try {
    for (;;) {
      const { done, value } = await untilDeadline(reader.read(), signal);
      if (done) break;
      size += value.byteLength;
      if (size > limit) return null;
      chunks.push(value);
    }
  } finally {
    if (size > limit || signal.aborted) reader.cancel().catch(() => {});
  }
  const out = new Uint8Array(size);
  let offset = 0;
  for (const c of chunks) {
    out.set(c, offset);
    offset += c.byteLength;
  }
  return out;
}

const TOO_LARGE = `The body is larger than ${MAX_BODY_BYTES / 1024} KB.`;
const TIMED_OUT = 'The report could not be sent in time. Please try again later.';

// deps: { config (from readConfig), fetch, limiter, daily, logins, now, log, signal }
// logins: a per-instance Map from token to the login of its account.
// signal is the request's deadline: when it aborts, the relay answers the 502.
export async function handleRequest(request, deps) {
  const started = deps.now();
  const { signal } = deps;
  const ip = clientIp(request.headers);
  const entry = { method: request.method, ip: logIp(ip) };

  const finish = (response, fields = {}) => {
    deps.log(
      JSON.stringify({
        at: new Date(started).toISOString(),
        ...entry,
        status: response.status,
        ...fields,
        ms: deps.now() - started,
      }),
    );
    return response;
  };

  try {
    if (request.method === 'OPTIONS') {
      return finish(new Response(null, { status: 204, headers: { Allow: 'POST, OPTIONS', 'Cache-Control': 'no-store' } }), {
        outcome: 'options',
      });
    }
    if (request.method !== 'POST') {
      return finish(error(405, 'Only POST is accepted.', { Allow: 'POST, OPTIONS' }), { outcome: 'method' });
    }

    const mediaType = (request.headers.get('content-type') ?? '').split(';')[0].trim().toLowerCase();
    if (mediaType !== 'application/json') {
      return finish(error(400, 'The body must be JSON, sent with Content-Type: application/json.'), {
        outcome: 'invalid',
      });
    }

    const declared = Number(request.headers.get('content-length'));
    if (Number.isFinite(declared) && declared > MAX_BODY_BYTES) {
      return finish(error(400, TOO_LARGE), { outcome: 'too_large' });
    }
    const bytes = await readLimited(request, MAX_BODY_BYTES, signal);
    if (bytes === null) return finish(error(400, TOO_LARGE), { outcome: 'too_large' });

    let parsed;
    try {
      const raw = new TextDecoder('utf-8', { fatal: true, ignoreBOM: false }).decode(bytes);
      parsed = JSON.parse(raw);
    } catch {
      return finish(error(400, 'The body is not valid JSON.'), { outcome: 'invalid', bytes: bytes.byteLength });
    }

    const checked = validateReport(parsed);
    if (!checked.ok) return finish(error(400, checked.error), { outcome: 'invalid', bytes: bytes.byteLength });
    const report = checked.report;
    Object.assign(entry, {
      kind: report.kind,
      chars: charCount(report.text),
      appFields: Object.keys(report.app).length,
    });

    const { config } = deps;
    if (!config.token || !isValidRepo(config.repo)) {
      return finish(error(503, 'The relay is not configured yet.'), { outcome: 'not_configured' });
    }

    // Every valid attempt counts against the caller, whatever happens next.
    const limit = deps.limiter.check(limitKey(ip));
    if (!limit.ok) {
      return finish(
        error(429, 'Too many reports from this address. Please try again later.', {
          'Retry-After': String(limit.retryAfter),
        }),
        { outcome: 'limited_caller' },
      );
    }

    const github = createGitHubClient({
      token: config.token,
      repo: config.repo,
      fetch: deps.fetch,
      signal,
      logins: deps.logins,
    });

    // One report at a time per instance: count today's relay issues on
    // GitHub, and if there is room create this one. If the count cannot be
    // taken, nothing is created. A creation whose outcome is unknown is never
    // repeated.
    // The issue is built before taking a turn, so a fault here is the 500
    // error and the queue is held only for the GitHub calls.
    const issue = {
      title: buildTitle(report.kind, report.text),
      body: buildBody(report),
      labels: buildLabels(report.kind),
    };
    // Where the request was when it failed, for the log: waiting its turn,
    // counting, or creating.
    let step = 'queue';
    let turn;
    try {
      turn = await deps.daily.run(
        {
          count: (dayStart, atLeast) => {
            step = 'count';
            return github.countRelayIssuesSince(dayStart, atLeast);
          },
          create: () => {
            step = 'create';
            return github.createIssue(issue);
          },
        },
        signal,
      );
    } catch (err) {
      // No usable answer from GitHub: out of time, or unreachable.
      if (err instanceof DeadlineExceeded) return finish(error(502, TIMED_OUT), { outcome: 'timeout', step });
      return finish(error(502, 'GitHub could not be reached. Please try again later.'), {
        outcome: step === 'create' ? 'github_unreachable' : 'count_failed',
      });
    }
    // GitHub's own count, before the floor: shows whether the count finds the
    // relay's issues at all (see the README's first-report checklist).
    entry.counted = turn.counted;
    if (!turn.ok) {
      return finish(
        error(429, 'The relay has taken as many reports as it can today. Please try again tomorrow.', {
          'Retry-After': String(turn.retryAfter),
        }),
        { outcome: 'limited_daily' },
      );
    }

    const { created } = turn;
    if (!created.ok) {
      return finish(error(502, 'GitHub did not accept the report. Please try again later.'), {
        outcome: 'github_refused',
        githubStatus: created.status,
      });
    }
    // The issue exists but GitHub's answer had no usable number: still a
    // success, so the app does not send it again, but with no link.
    if (created.number === undefined) {
      return finish(json(201, { ok: true }), { outcome: 'created_unconfirmed', labelled: created.labelled });
    }
    return finish(json(201, { ok: true, number: created.number, url: created.url }), {
      outcome: 'created',
      issue: created.number,
      labelled: created.labelled,
    });
  } catch (err) {
    if (err instanceof DeadlineExceeded) return finish(error(502, TIMED_OUT), { outcome: 'timeout' });
    return finish(error(500, 'Something went wrong in the relay.'), { outcome: 'error' });
  }
}
