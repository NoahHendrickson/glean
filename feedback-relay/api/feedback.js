// Vercel Function: POST /api/feedback. The logic is in lib/relay.js.

import { handleRequest, limiterFromEnv } from '../lib/relay.js';

// One limiter per function instance; see lib/ratelimit.js for what that means.
const limiter = limiterFromEnv(process.env);

function handle(request) {
  return handleRequest(request, {
    env: process.env,
    fetch: globalThis.fetch,
    limiter,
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
