import './helpers.js';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { validateReport } from '../lib/validate.js';

const ok = (v) => {
  const r = validateReport(v);
  assert.equal(r.ok, true, r.error);
  return r.report;
};
const bad = (v, pattern) => {
  const r = validateReport(v);
  assert.equal(r.ok, false);
  assert.match(r.error, pattern);
};

test('accepts a minimal bug and trims the text', () => {
  assert.deepEqual(ok({ kind: 'bug', text: '  crash on save \n' }), { kind: 'bug', text: 'crash on save', app: {} });
});

test('accepts feedback with every app field', () => {
  const app = { version: '0.4.6', os: 'Windows 11 26300', gpu: 'RTX 5090', display: '2560x1440 at 240 Hz', settings: 'AV1' };
  assert.deepEqual(ok({ kind: 'feedback', text: 'nice', app }).app, app);
});

test('rejects bodies that are not objects', () => {
  for (const v of [null, [], 'text', 3, true]) bad(v, /JSON object/);
});

test('rejects a wrong or missing kind', () => {
  bad({ kind: 'Bug', text: 'x' }, /kind must be/);
  bad({ kind: 'question', text: 'x' }, /kind must be/);
  bad({ text: 'x' }, /kind must be/);
  bad({ kind: ['bug'], text: 'x' }, /kind must be "bug" or "feedback"\./);
  bad({ kind: 'constructor', text: 'x' }, /kind must be/);
  bad({ kind: 'bug', text: 'x', app: { toString: 'x' } }, /app has "toString"/);
});

test('rejects missing, non-string, empty and whitespace-only text', () => {
  bad({ kind: 'bug' }, /text must be a string/);
  bad({ kind: 'bug', text: 5 }, /text must be a string/);
  bad({ kind: 'bug', text: '' }, /text is empty/);
  bad({ kind: 'bug', text: ' \n\t ' }, /text is empty/);
  bad({ kind: 'bug', text: '\u0001\u0002\u202E' }, /text is empty/);
});

test('text limit is 4000 characters after trimming, counted in code points', () => {
  ok({ kind: 'bug', text: 'a'.repeat(4000) });
  ok({ kind: 'bug', text: `   ${'a'.repeat(4000)}   ` });
  ok({ kind: 'bug', text: '\u{1F600}'.repeat(4000) });
  bad({ kind: 'bug', text: 'a'.repeat(4001) }, /longer than 4000/);
});

test('rejects unknown top-level and app fields', () => {
  bad({ kind: 'bug', text: 'x', extra: 1 }, /"extra" the relay does not accept/);
  bad({ kind: 'bug', text: 'x', app: { cpu: 'x' } }, /app has "cpu"/);
  bad(JSON.parse('{"kind":"bug","text":"x","__proto__":{}}'), /does not accept/);
  bad({ kind: 'bug', text: 'x', ['<b>' + 'k'.repeat(100)]: 1 }, /has a field the relay/);
});

test('app must be an object of strings of at most 200 characters', () => {
  bad({ kind: 'bug', text: 'x', app: 'v1' }, /app must be an object/);
  bad({ kind: 'bug', text: 'x', app: [] }, /app must be an object/);
  bad({ kind: 'bug', text: 'x', app: { version: 4 } }, /app.version must be a string/);
  bad({ kind: 'bug', text: 'x', app: { gpu: 'g'.repeat(201) } }, /app.gpu is longer than 200/);
  ok({ kind: 'bug', text: 'x', app: { gpu: 'g'.repeat(200) } });
});

test('null app and null or empty app fields are treated as absent', () => {
  assert.deepEqual(ok({ kind: 'bug', text: 'x', app: null }).app, {});
  assert.deepEqual(ok({ kind: 'bug', text: 'x', app: { version: null, os: '  ', gpu: 'RTX' } }).app, { gpu: 'RTX' });
});

test('app fields are flattened to one line', () => {
  assert.equal(ok({ kind: 'bug', text: 'x', app: { os: 'Windows\n11\r\n## hi' } }).app.os, 'Windows 11 ## hi');
});

test('the 200-character limit applies to app fields as received, before spaces are collapsed', () => {
  bad({ kind: 'bug', text: 'x', app: { os: 'a' + ' '.repeat(199) + 'b' } }, /app.os is longer than 200/);
  assert.equal(ok({ kind: 'bug', text: 'x', app: { os: 'a' + ' '.repeat(198) + 'b' } }).app.os, 'a b');
});

test('the 4000-character limit applies to the text as received, after trimming', () => {
  bad({ kind: 'bug', text: 'a'.repeat(3000) + '\u0001'.repeat(1001) + 'b' }, /longer than 4000/);
  ok({ kind: 'bug', text: '  ' + 'a'.repeat(3999) + '\u0001  ' });
});

test('a text of only invisible characters is empty; the limit still counts the text as sent', () => {
  for (const text of ['\u200B\u2060', '\u3164', ' \u{E0001}\u{E0068}\u{E0069} ', '\u00AD\n\u115F\u1160\uFFA0']) {
    bad({ kind: 'bug', text }, /text is empty/);
  }
  bad({ kind: 'bug', text: 'a' + '\u200B'.repeat(4000) }, /longer than 4000/);
  assert.equal(ok({ kind: 'bug', text: '\u200Bhi\u2060' }).text, 'hi');
});

test('app fields lose invisible characters too', () => {
  assert.deepEqual(ok({ kind: 'bug', text: 'x', app: { gpu: 'RTX\u200B 4090\u{E0041}', os: '\u3164' } }).app, { gpu: 'RTX 4090' });
});

test('a text of only selectors or grapheme joiners is empty', () => {
  for (const text of ['\uFE0F', '\uFE0E\uFE0F', ' \uFE0F ', '\u{E0100}\u{E01EF}', '\uFE00\u034F', '\n\uFE0F\n\u034F']) {
    bad({ kind: 'bug', text }, /text is empty/);
  }
});
