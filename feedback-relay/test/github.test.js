// The GitHub client on its own, for what the handler cannot show: each of
// the two deadline guards in it.
import { mockGitHub, issueResponse } from './helpers.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createGitHubClient } from '../lib/github.js';
import { DeadlineExceeded } from '../lib/deadline.js';
import { MARKER } from '../lib/format.js';

const LABEL_422 = { message: 'Validation Failed', errors: [{ resource: 'Label', code: 'invalid', field: 'name' }] };
const issue = { title: 'Bug: x', body: `${MARKER}\nx`, labels: ['from-app', 'bug'] };

function client(github, signal) {
  return createGitHubClient({ token: 't', repo: 'o/r', fetch: github.fetch, signal, logins: new Map() });
}

// A deadline that is announced only by its abort event, with `aborted`
// still reading false. It lets a test see the guard that reacts to the
// event without the guard that reads `aborted` covering for it.
function eventOnlyDeadline() {
  const target = new EventTarget();
  target.aborted = false;
  target.fire = () => target.dispatchEvent(new Event('abort'));
  return target;
}

test('guard before each call: once the deadline has passed, fetch is not even called', async () => {
  const github = mockGitHub({ 'POST /issues': () => [201, issueResponse(1)] });
  const deadline = new AbortController();
  deadline.abort();
  await assert.rejects(client(github, deadline.signal).createIssue(issue), DeadlineExceeded);
  await assert.rejects(client(github, deadline.signal).countRelayIssuesSince(0, 50), DeadlineExceeded);
  assert.equal(github.calls.length, 0);
});

test('guard in label recovery: a deadline while creating labels ends the creation, with no unlabelled attempt', async () => {
  const deadline = eventOnlyDeadline();
  const github = mockGitHub({
    'POST /issues': () => [422, LABEL_422],
    'POST /labels': async () => {
      // Fire once the call is in flight and its waits are listening.
      await null;
      deadline.fire();
      return [201, {}];
    },
  });
  await assert.rejects(client(github, deadline).createIssue(issue), DeadlineExceeded);
  assert.equal(github.count('POST', '/issues'), 1);
  assert.equal(github.count('POST', '/labels'), 1);
});
