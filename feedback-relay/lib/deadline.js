// One deadline per request. Every wait on something outside the function
// (reading the request body, a GitHub call, reading GitHub's answer, waiting
// for the daily-cap queue) goes through untilDeadline, so the relay always
// answers before the host's own time limit.

export class DeadlineExceeded extends Error {}

// Resolves or rejects like promise, but rejects with DeadlineExceeded as soon
// as signal aborts. The promise itself is not cancelled; callers that can
// cancel (fetch, stream readers) are given the same signal.
export function untilDeadline(promise, signal) {
  if (signal.aborted) {
    Promise.resolve(promise).catch(() => {});
    return Promise.reject(new DeadlineExceeded());
  }
  return new Promise((resolve, reject) => {
    const onAbort = () => reject(new DeadlineExceeded());
    signal.addEventListener('abort', onAbort, { once: true });
    Promise.resolve(promise).then(
      (value) => {
        signal.removeEventListener('abort', onAbort);
        resolve(value);
      },
      (err) => {
        signal.removeEventListener('abort', onAbort);
        reject(err);
      },
    );
  });
}
