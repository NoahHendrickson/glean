// The request handler, as a plain function from a web Request to a Response.
// Everything it needs from outside (environment, fetch, clock, limiter, log)
// is passed in, so tests can run it without the network.

import { validateReport, MAX_BODY_BYTES, charCount } from './validate.js';
import { buildTitle, buildBody, buildLabels } from './format.js';
import { clientIp, limitKey, logIp, startOfUtcDay, secondsUntilNextUtcDay, RateLimiter } from './ratelimit.js';
import { createGitHubClient, isValidRepo, GitHubUnreachable } from './github.js';

export const DEFAULT_REPO = 'NoahHendrickson/glean';
const MAX_DAILY_CAP = 100;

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

export function limiterFromEnv(env, now = Date.now) {
  const config = readConfig(env);
  return new RateLimiter({ perIpLimit: config.perHour, dailyCap: config.dailyCap, now });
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

// Reads the body, giving up as soon as it passes limit bytes.
// Returns a Uint8Array, or null when it is too large.
async function readLimited(request, limit) {
  if (!request.body) return new Uint8Array(0);
  const reader = request.body.getReader();
  const chunks = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.byteLength;
    if (size > limit) {
      await reader.cancel().catch(() => {});
      return null;
    }
    chunks.push(value);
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

// deps: { env, fetch, limiter, now, log }
export async function handleRequest(request, deps) {
  const started = deps.now();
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
    const bytes = await readLimited(request, MAX_BODY_BYTES);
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

    const limit = deps.limiter.check(limitKey(ip));
    if (!limit.ok) {
      const message =
        limit.reason === 'daily'
          ? 'The relay has taken as many reports as it can today. Please try again tomorrow.'
          : 'Too many reports from this address. Please try again later.';
      return finish(error(429, message, { 'Retry-After': String(limit.retryAfter) }), {
        outcome: `limited_${limit.reason}`,
      });
    }

    const github = createGitHubClient({ token: config.token, repo: config.repo, fetch: deps.fetch });

    // The durable part of the daily cap: count today's issues on GitHub itself.
    const today = await github.countFromAppSince(startOfUtcDay(deps.now()));
    if (today !== null) {
      // This attempt was already counted by the limiter, so GitHub's count
      // plus this one is the number to compare against the cap.
      deps.limiter.observeDailyCount(today + 1);
      if (today >= config.dailyCap) {
        return finish(
          error(429, 'The relay has taken as many reports as it can today. Please try again tomorrow.', {
            'Retry-After': String(secondsUntilNextUtcDay(deps.now())),
          }),
          { outcome: 'limited_daily' },
        );
      }
    }

    let created;
    try {
      created = await github.createIssue({
        title: buildTitle(report.kind, report.text),
        body: buildBody(report),
        labels: buildLabels(report.kind),
      });
    } catch (e) {
      if (e instanceof GitHubUnreachable) {
        return finish(error(502, 'GitHub could not be reached. Please try again later.'), {
          outcome: 'github_unreachable',
        });
      }
      throw e;
    }

    if (!created.ok) {
      return finish(error(502, 'GitHub did not accept the report. Please try again later.'), {
        outcome: 'github_refused',
        githubStatus: created.status,
      });
    }
    return finish(json(201, { ok: true, number: created.number, url: created.url }), {
      outcome: 'created',
      issue: created.number,
      labelled: created.labelled,
    });
  } catch {
    return finish(error(500, 'Something went wrong in the relay.'), { outcome: 'error' });
  }
}
