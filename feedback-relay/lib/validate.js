// Checks a parsed request body against the contract and returns a clean report.

import { cleanText, cleanLine, KINDS, APP_FIELDS } from './format.js';

export const MAX_BODY_BYTES = 16 * 1024;
const MAX_TEXT_CHARS = 4000;
const MAX_APP_FIELD_CHARS = 200;
const TOP_FIELDS = ['kind', 'text', 'app'];
const KIND_NAMES = Object.keys(KINDS);

// Length in Unicode code points, so an emoji counts as one character.
export function charCount(s) {
  let n = 0;
  for (const _ of s) n++;
  return n;
}

function isPlainObject(v) {
  return v !== null && typeof v === 'object' && !Array.isArray(v);
}

// Only echo a field name back when it is short and boring.
function fieldName(key) {
  return /^[A-Za-z0-9_]{1,40}$/.test(key) ? `"${key}"` : 'a field';
}

function fail(error) {
  return { ok: false, error };
}

// value: the result of JSON.parse. Returns { ok: true, report } or { ok: false, error }.
// report: { kind, text, app } where text is cleaned and trimmed and app holds only
// the fields that were given as non-empty strings.
export function validateReport(value) {
  if (!isPlainObject(value)) return fail('The body must be a JSON object.');

  for (const key of Object.keys(value)) {
    if (!TOP_FIELDS.includes(key)) return fail(`The body has ${fieldName(key)} the relay does not accept.`);
  }

  if (typeof value.kind !== 'string' || !Object.hasOwn(KINDS, value.kind)) {
    return fail(`kind must be ${KIND_NAMES.map((k) => `"${k}"`).join(' or ')}.`);
  }

  if (typeof value.text !== 'string') return fail('text must be a string.');
  // The limit applies to the text as received (trimmed); emptiness to what is
  // left after cleaning.
  if (charCount(value.text.trim()) > MAX_TEXT_CHARS) return fail(`text is longer than ${MAX_TEXT_CHARS} characters.`);
  const text = cleanText(value.text).trim();
  if (text.length === 0) return fail('text is empty.');

  const app = {};
  if (value.app !== undefined && value.app !== null) {
    if (!isPlainObject(value.app)) return fail('app must be an object.');
    for (const key of Object.keys(value.app)) {
      if (!Object.hasOwn(APP_FIELDS, key)) return fail(`app has ${fieldName(key)} the relay does not accept.`);
      const raw = value.app[key];
      if (raw === undefined || raw === null) continue;
      if (typeof raw !== 'string') return fail(`app.${key} must be a string.`);
      // The limit applies to the value as received, before any cleaning.
      if (charCount(raw) > MAX_APP_FIELD_CHARS) {
        return fail(`app.${key} is longer than ${MAX_APP_FIELD_CHARS} characters.`);
      }
      const clean = cleanLine(raw);
      if (clean.length > 0) app[key] = clean;
    }
  }

  return { ok: true, report: { kind: value.kind, text, app } };
}
