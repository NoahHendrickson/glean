// In-memory limits: a sliding window per caller and a cap per UTC day.
//
// This lives in the memory of one function instance. It is reset when the
// instance is recycled and is not shared between instances or regions, so on
// its own it is best effort. The relay also counts today's issues on GitHub
// before creating one (see relay.js), which is durable, and the Vercel
// Firewall rule in the README limits each IP before the function runs.

import { isIP } from 'node:net';

const HOUR_MS = 60 * 60 * 1000;
const DAY_MS = 24 * HOUR_MS;

export function startOfUtcDay(ms) {
  return Math.floor(ms / DAY_MS) * DAY_MS;
}

export function secondsUntilNextUtcDay(ms) {
  return Math.max(1, Math.ceil((startOfUtcDay(ms) + DAY_MS - ms) / 1000));
}

export class RateLimiter {
  constructor({ perIpLimit = 5, windowMs = HOUR_MS, dailyCap = 50, now = Date.now, maxKeys = 10000 } = {}) {
    this.perIpLimit = perIpLimit;
    this.windowMs = windowMs;
    this.dailyCap = dailyCap;
    this.now = now;
    this.maxKeys = maxKeys;
    this.hits = new Map(); // key -> ascending timestamps inside the window
    this.day = startOfUtcDay(now());
    this.dayCount = 0;
  }

  rollDay(t) {
    const day = startOfUtcDay(t);
    if (day !== this.day) {
      this.day = day;
      this.dayCount = 0;
    }
  }

  // Checks one attempt by key and records it when allowed.
  // Returns { ok: true } or { ok: false, reason: 'caller' | 'daily', retryAfter } (seconds).
  check(key) {
    const t = this.now();
    this.rollDay(t);

    const recent = (this.hits.get(key) ?? []).filter((ts) => ts > t - this.windowMs);
    if (recent.length >= this.perIpLimit) {
      this.store(key, recent);
      const retryAfter = Math.max(1, Math.ceil((recent[0] + this.windowMs - t) / 1000));
      return { ok: false, reason: 'caller', retryAfter };
    }
    if (this.dayCount >= this.dailyCap) {
      this.store(key, recent);
      return { ok: false, reason: 'daily', retryAfter: secondsUntilNextUtcDay(t) };
    }

    recent.push(t);
    this.store(key, recent);
    this.dayCount++;
    return { ok: true };
  }

  // Raises today's count to what GitHub reports, so a new instance learns
  // about issues that other instances created.
  observeDailyCount(count) {
    this.rollDay(this.now());
    if (count > this.dayCount) this.dayCount = count;
  }

  dailyFull() {
    this.rollDay(this.now());
    return this.dayCount >= this.dailyCap;
  }

  store(key, recent) {
    this.hits.delete(key);
    if (recent.length > 0) this.hits.set(key, recent);
    // Map keeps insertion order, and store() re-inserts, so the first keys are
    // the least recently seen. Drop those when the map grows too big.
    while (this.hits.size > this.maxKeys) {
      this.hits.delete(this.hits.keys().next().value);
    }
  }
}

// Expands an IPv6 address to eight 16-bit groups, or returns null.
function ipv6Groups(ip) {
  if (isIP(ip) !== 6) return null;
  let addr = ip.toLowerCase().split('%')[0];
  // Embedded IPv4 tail, as in ::ffff:1.2.3.4
  const v4 = addr.match(/(\d+)\.(\d+)\.(\d+)\.(\d+)$/);
  if (v4) {
    const [a, b, c, d] = v4.slice(1).map(Number);
    addr = addr.slice(0, v4.index) + ((a << 8) | b).toString(16) + ':' + ((c << 8) | d).toString(16);
  }
  const [headPart, tailPart] = addr.split('::');
  const head = headPart ? headPart.split(':') : [];
  const tail = tailPart !== undefined && tailPart !== '' ? tailPart.split(':') : [];
  const fill = addr.includes('::') ? 8 - head.length - tail.length : 0;
  const groups = [...head, ...Array(fill).fill('0'), ...tail].map((g) => parseInt(g, 16));
  return groups.length === 8 ? groups : null;
}

function mappedIpv4(groups) {
  const isMapped = groups.slice(0, 5).every((g) => g === 0) && groups[5] === 0xffff;
  if (!isMapped) return null;
  return [groups[6] >> 8, groups[6] & 255, groups[7] >> 8, groups[7] & 255].join('.');
}

// The caller's IP as Vercel reports it. Vercel sets x-real-ip and overwrites
// x-forwarded-for, so neither can be forged by the caller.
export function clientIp(headers) {
  const candidates = [headers.get('x-real-ip'), (headers.get('x-forwarded-for') ?? '').split(',')[0]];
  for (const c of candidates) {
    const ip = (c ?? '').trim();
    if (isIP(ip)) return ip;
  }
  return null;
}

// The rate-limit key: the full IPv4 address, or the /64 prefix for IPv6,
// since one IPv6 host usually controls a whole /64.
export function limitKey(ip) {
  if (!ip) return 'unknown';
  if (isIP(ip) === 4) return ip;
  const groups = ipv6Groups(ip);
  if (!groups) return 'unknown';
  const v4 = mappedIpv4(groups);
  if (v4) return v4;
  return groups.slice(0, 4).map((g) => g.toString(16)).join(':') + '::/64';
}

// The IP as it may appear in logs: IPv4 cut to /24, IPv6 to /48.
export function logIp(ip) {
  if (!ip) return 'unknown';
  if (isIP(ip) === 4) return ip.split('.').slice(0, 3).join('.') + '.0/24';
  const groups = ipv6Groups(ip);
  if (!groups) return 'unknown';
  const v4 = mappedIpv4(groups);
  if (v4) return logIp(v4);
  return groups.slice(0, 3).map((g) => g.toString(16)).join(':') + '::/48';
}
