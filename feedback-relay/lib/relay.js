// The request handler, as a plain function from a web Request to a Response.
// Everything it needs from outside (environment, fetch, clock, limits, log,
// deadline) is passed in, so tests can run it without the network.

import { validateReport, MAX_BODY_BYTES, charCount } from './validate.js';
import { buildTitle, buildBody, buildLabels } from './format.js';
import { clientIp, limitKey, logIp, RateLimiter } from './ratelimit.js';
import { DailyGate } from './daily.js';
import { untilDeadline, DeadlineExceeded } from './deadline.js';
import { createGitHubClient, isValidRepo } from './github.js';

export const DEFAULT_REPO = 'NoahHendrickson/glean';
const MAX_DAILY_CAP = 100;
// The whole request must finish within this, comfortably under the function's
// maxDuration in vercel.json (20 s).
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

// The per-instance state: the per-caller limiter and the daily gate.
export function stateFromEnv(env, now = Date.now) {
  const config = readConfig(env);
  return {
    limiter: new RateLimiter({ perIpLimit: config.perHour, now }),
    daily: new DailyGate({ cap: config.dailyCap, now }),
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

const TOO_LARGE = 'The body is larger than 16 KB.';
const DAILY_FULL = 'The relay has taken as many reports as it can today. Please try again tomorrow.';
const UNREACHABLE = 'GitHub could not be reached. Please try again later.';
const REFUSED = 'GitHub did not accept the report. Please try again later.';
const TIMED_OUT = 'The report could not be sent in time. Please try again later.';

// deps: { env, fetch, limiter, daily, now, log, deadlineMs? }
export async function handleRequest(request, deps) {
  const started = deps.now();
  const signal = AbortSignal.timeout(deps.deadlineMs ?? REQUEST_DEADLINE_MS);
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

    const config = readConfig(deps.env);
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

    const github = createGitHubClient({ token: config.token, repo: config.repo, fetch: deps.fetch, signal });

    // Count today's relay issues on GitHub and reserve a place, one request
    // at a time. If the count cannot be taken, nothing is created.
    let place;
    try {
      place = await deps.daily.reserve((dayStart) => github.countRelayIssuesSince(dayStart, deps.daily.cap), signal);
    } catch (err) {
      if (err instanceof DeadlineExceeded) return finish(error(502, TIMED_OUT), { outcome: 'timeout', step: 'count' });
      return finish(error(502, UNREACHABLE), { outcome: 'count_failed' });
    }
    if (!place.ok) {
      return finish(error(429, DAILY_FULL, { 'Retry-After': String(place.retryAfter) }), { outcome: 'limited_daily' });
    }

    let created;
    try {
      created = await github.createIssue({
        title: buildTitle(report.kind, report.text),
        body: buildBody(report),
        labels: buildLabels(report.kind),
      });
    } catch (err) {
      // The issue may or may not exist: keep the place for a while, never retry.
      place.release('uncertain');
      if (err instanceof DeadlineExceeded) return finish(error(502, TIMED_OUT), { outcome: 'timeout', step: 'create' });
      return finish(error(502, UNREACHABLE), { outcome: 'github_unreachable' });
    }

    if (!created.ok) {
      place.release(created.uncertain ? 'uncertain' : 'done');
      return finish(error(502, REFUSED), { outcome: 'github_refused', githubStatus: created.status });
    }
    place.release('done');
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
