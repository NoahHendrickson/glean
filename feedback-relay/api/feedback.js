// Vercel Function: POST /api/feedback. The logic is in lib/relay.js.

import { handleRequest, readConfig, REQUEST_DEADLINE_MS } from '../lib/relay.js';
import { RateLimiter } from '../lib/ratelimit.js';
import { DailyGate } from '../lib/daily.js';

// Read once per function instance, with one limiter, one daily gate and one
// cache of the token's login per instance; see lib/ratelimit.js and
// lib/daily.js for what that means.
const config = readConfig(process.env);
const limiter = new RateLimiter({ perIpLimit: config.perHour });
const daily = new DailyGate({ cap: config.dailyCap });
const logins = new Map();

function handle(request) {
  return handleRequest(request, {
    config,
    fetch: globalThis.fetch,
    limiter,
    daily,
    logins,
    now: Date.now,
    log: (line) => console.log(line),
    signal: AbortSignal.timeout(REQUEST_DEADLINE_MS),
  });
}

export const GET = handle;
export const HEAD = handle;
export const POST = handle;
export const PUT = handle;
export const PATCH = handle;
export const DELETE = handle;
export const OPTIONS = handle;
