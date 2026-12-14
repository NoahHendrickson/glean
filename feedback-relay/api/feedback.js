// Vercel Function: POST /api/feedback. The logic is in lib/relay.js.

import { handleRequest, stateFromEnv } from '../lib/relay.js';

// One limiter and one daily gate per function instance; see lib/ratelimit.js
// and lib/daily.js for what that means.
const { limiter, daily } = stateFromEnv(process.env);

function handle(request) {
  return handleRequest(request, {
    env: process.env,
    fetch: globalThis.fetch,
    limiter,
    daily,
    now: Date.now,
    log: (line) => console.log(line),
  });
}

export const GET = handle;
export const HEAD = handle;
export const POST = handle;
export const PUT = handle;
export const PATCH = handle;
export const DELETE = handle;
export const OPTIONS = handle;
