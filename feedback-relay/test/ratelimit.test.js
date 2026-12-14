import './helpers.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { RateLimiter, limitKey, logIp, clientIp, secondsUntilNextUtcDay } from '../lib/ratelimit.js';

function clock(start = Date.UTC(2026, 11, 14, 12, 0, 0)) {
  let t = start;
  const now = () => t;
  now.advance = (ms) => {
    t += ms;
  };
  return now;
}

const MIN = 60 * 1000;
const HOUR = 60 * MIN;

test('allows the limit per caller, then refuses with Retry-After', () => {
  const now = clock();
  const rl = new RateLimiter({ perIpLimit: 3, dailyCap: 100, now });
  for (let i = 0; i < 3; i++) {
    assert.equal(rl.check('a').ok, true);
    now.advance(MIN);
  }
  const refused = rl.check('a');
  assert.equal(refused.ok, false);
  assert.equal(refused.reason, 'caller');
  // The first attempt was 3 minutes ago, so it leaves the window in 57 minutes.
  assert.equal(refused.retryAfter, 57 * 60);
  // Another caller is not affected.
  assert.equal(rl.check('b').ok, true);
});

test('the window slides: old attempts stop counting', () => {
  const now = clock();
  const rl = new RateLimiter({ perIpLimit: 2, dailyCap: 100, now });
  assert.equal(rl.check('a').ok, true);
  now.advance(30 * MIN);
  assert.equal(rl.check('a').ok, true);
  assert.equal(rl.check('a').ok, false);
  now.advance(30 * MIN + 1);
  assert.equal(rl.check('a').ok, true);
  assert.equal(rl.check('a').ok, false);
});

test('refused attempts do not extend the window', () => {
  const now = clock();
  const rl = new RateLimiter({ perIpLimit: 1, dailyCap: 100, now });
  assert.equal(rl.check('a').ok, true);
  for (let i = 0; i < 10; i++) {
    now.advance(5 * MIN);
    assert.equal(rl.check('a').ok, false);
  }
  now.advance(10 * MIN + 1);
  assert.equal(rl.check('a').ok, true);
});

test('daily cap applies across callers and resets at UTC midnight', () => {
  const now = clock(Date.UTC(2026, 11, 14, 23, 0, 0));
  const rl = new RateLimiter({ perIpLimit: 100, dailyCap: 3, now });
  assert.equal(rl.check('a').ok, true);
  assert.equal(rl.check('b').ok, true);
  assert.equal(rl.check('c').ok, true);
  const refused = rl.check('d');
  assert.equal(refused.ok, false);
  assert.equal(refused.reason, 'daily');
  assert.equal(refused.retryAfter, 3600);
  now.advance(HOUR);
  assert.equal(rl.check('d').ok, true);
});

test('observeDailyCount raises the count but never lowers it', () => {
  const now = clock();
  const rl = new RateLimiter({ perIpLimit: 100, dailyCap: 5, now });
  rl.check('a');
  rl.observeDailyCount(5);
  assert.equal(rl.dailyFull(), true);
  rl.observeDailyCount(0);
  assert.equal(rl.dailyFull(), true);
  assert.equal(rl.check('b').reason, 'daily');
});

test('memory is bounded: the least recently seen callers are dropped', () => {
  const now = clock();
  const rl = new RateLimiter({ perIpLimit: 1, dailyCap: 1e9, now, maxKeys: 100 });
  for (let i = 0; i < 1000; i++) rl.check(`k${i}`);
  assert.equal(rl.hits.size, 100);
  assert.ok(rl.hits.has('k999'));
  assert.ok(!rl.hits.has('k0'));
});

test('secondsUntilNextUtcDay', () => {
  assert.equal(secondsUntilNextUtcDay(Date.UTC(2026, 0, 1, 23, 59, 30)), 30);
  assert.equal(secondsUntilNextUtcDay(Date.UTC(2026, 0, 1, 0, 0, 0)), 86400);
});

test('limit keys: full IPv4, /64 for IPv6, mapped IPv4 unwrapped', () => {
  assert.equal(limitKey('203.0.113.7'), '203.0.113.7');
  assert.equal(limitKey('2001:db8:1:2:aaaa::1'), '2001:db8:1:2::/64');
  assert.equal(limitKey('2001:db8:1:2:bbbb::9'), '2001:db8:1:2::/64');
  assert.equal(limitKey('::ffff:203.0.113.7'), '203.0.113.7');
  assert.equal(limitKey('::1'), '0:0:0:0::/64');
  assert.equal(limitKey(null), 'unknown');
  assert.equal(limitKey('nonsense'), 'unknown');
});

test('logged IPs are truncated: /24 for IPv4, /48 for IPv6', () => {
  assert.equal(logIp('203.0.113.7'), '203.0.113.0/24');
  assert.equal(logIp('2001:db8:1:2:aaaa::1'), '2001:db8:1::/48');
  assert.equal(logIp('::ffff:203.0.113.7'), '203.0.113.0/24');
  assert.equal(logIp(undefined), 'unknown');
});

test('clientIp prefers x-real-ip, falls back to the first x-forwarded-for entry, ignores junk', () => {
  assert.equal(clientIp(new Headers({ 'x-real-ip': '198.51.100.1', 'x-forwarded-for': '10.0.0.1' })), '198.51.100.1');
  assert.equal(clientIp(new Headers({ 'x-forwarded-for': '198.51.100.2, 10.0.0.1' })), '198.51.100.2');
  assert.equal(clientIp(new Headers({ 'x-real-ip': 'evil' })), null);
  assert.equal(clientIp(new Headers()), null);
});
