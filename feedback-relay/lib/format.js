// Turns an untrusted report into a GitHub issue title and body that cannot
// mention anyone, reference or change other issues, or break the layout.
//
// The approach (see README, "How the text is made harmless"):
// - Control characters and bidirectional overrides are removed.
// - The person's text and the app fields go inside fenced code blocks. GitHub
//   renders code blocks as literal text: no @mentions, no #references, no
//   links, images, HTML or formatting. The fence is longer than any run of
//   backticks in the content, so the content cannot close it.
// - Long lines are wrapped before they go in the block, so nothing scrolls
//   far sideways; runs of blank lines are shortened.
// - The title is plain text, but GitHub may still link or format parts of it,
//   so anything that could be (@name, #123, GH-123, URLs, www., commit-like
//   hex runs) is broken up with zero-width spaces and backticks become
//   straight quotes. How GitHub renders titles has not been checked against
//   the real site.

const ZWSP = '\u200B';

// The kinds of report: what each puts before the title and which label it gets.
export const KINDS = {
  bug: { title: 'Bug', label: 'bug' },
  feedback: { title: 'Feedback', label: 'feedback' },
};

// Every label the relay applies, and how it is created when it is missing.
export const LABELS = {
  'from-app': { color: '5319e7', description: 'Sent from the in-app bug button' },
  bug: { color: 'd73a4a', description: "Something isn't working" },
  feedback: { color: '0e8a16', description: 'Feedback sent from the app' },
};

// The app fields the relay accepts, and how each is labelled in the issue.
export const APP_FIELDS = {
  version: 'Version',
  os: 'OS',
  gpu: 'GPU',
  display: 'Display',
  settings: 'Settings',
};

// The first line of every issue body the relay writes. The daily cap counts
// the relay's issues by it (see github.js), whatever happened to their
// labels. An HTML comment, so it does not show on the page.
export const MARKER = '<!-- reverie-feedback-relay -->';
const WRAP_WIDTH = 100;
const TITLE_MAX_CHARS = 80;

// C0 and C1 control characters except tab and newline.
const CONTROL_RE = /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F]/g;
// Bidirectional marks, embeddings, overrides and isolates, plus the byte order mark.
const BIDI_RE = /[\u061C\u200E\u200F\u202A-\u202E\u2066-\u2069\uFEFF]/g;

// Normalises untrusted multi-line text: well-formed Unicode, \n line endings,
// tabs as spaces, no control or bidi characters.
export function cleanText(s) {
  return s
    .toWellFormed()
    .replace(/\r\n?|[\u0085\u2028\u2029]/g, '\n')
    .replace(/\t/g, '    ')
    .replace(CONTROL_RE, '')
    .replace(BIDI_RE, '');
}

// Normalises an untrusted single-line value: cleanText, then all whitespace
// (including newlines) collapsed to single spaces and trimmed.
export function cleanLine(s) {
  return cleanText(s).replace(/\s+/g, ' ').trim();
}

// Makes plain text (the title) inert: nothing in it can mention, reference,
// link or format. Zero-width spaces break the patterns GitHub looks for, so
// the text reads the same:
// - after every @ (mentions, team mentions, e-mail addresses) and # (issue
//   references, including owner/repo#1), and inside GH-123;
// - between a URL scheme's colon and its slashes, and after www;
// - after every 6 hex digits in a longer run, so nothing reads as a commit
//   hash (GitHub links 7 to 40).
// Backticks become straight quotes, so nothing becomes inline code.
function defuse(s) {
  return s
    .replace(/`/g, "'")
    .replace(/@/g, '@' + ZWSP)
    .replace(/#/g, '#' + ZWSP)
    .replace(/\b(GH)-(?=\d)/gi, '$1-' + ZWSP)
    .replace(/:\/\//g, ':' + ZWSP + '//')
    .replace(/\b(www)\./gi, '$1' + ZWSP + '.')
    .replace(/[0-9a-f]{6}(?=[0-9a-f])/gi, '$&' + ZWSP);
}

// Cuts s to at most max code points, at a word boundary when one is not too
// far back, and marks the cut with "...".
function truncateAtWord(s, max) {
  const chars = Array.from(s);
  if (chars.length <= max) return s;
  let cut = chars.slice(0, max).join('');
  const space = cut.lastIndexOf(' ');
  if (space >= Math.floor(max / 2)) cut = cut.slice(0, space);
  return cut.trimEnd() + '...';
}

export function buildTitle(kind, text) {
  const prefix = `${KINDS[kind].title}: `;
  const firstLine = cleanText(text).split('\n').map(cleanLine).find((l) => l.length > 0) ?? '';
  const summary = firstLine.length > 0 ? truncateAtWord(firstLine, TITLE_MAX_CHARS) : '(no summary)';
  return prefix + defuse(summary);
}

// Wraps each line to at most width code points (at a space when possible,
// otherwise a hard cut), drops trailing spaces and keeps at most two blank
// lines in a row.
export function wrapLines(text, width = WRAP_WIDTH) {
  const out = [];
  let blanks = 0;
  for (const rawLine of text.split('\n')) {
    let line = rawLine.trimEnd();
    if (line.length === 0) {
      blanks++;
      if (blanks <= 2) out.push('');
      continue;
    }
    blanks = 0;
    let chars = Array.from(line);
    while (chars.length > width) {
      const head = chars.slice(0, width + 1).join('');
      let breakAt = head.lastIndexOf(' ');
      let piece;
      if (breakAt > 0) {
        piece = head.slice(0, breakAt);
      } else {
        piece = chars.slice(0, width).join('');
      }
      out.push(piece.trimEnd());
      chars = Array.from(line.slice(piece.length).replace(/^ +/, ''));
      line = chars.join('');
    }
    out.push(line);
  }
  while (out.length > 0 && out[out.length - 1] === '') out.pop();
  return out.join('\n');
}

// A backtick fence longer than any backtick run in content, so the content
// can never contain a line that closes it.
export function fenceFor(content) {
  let longest = 0;
  for (const run of content.match(/`+/g) ?? []) longest = Math.max(longest, run.length);
  return '`'.repeat(Math.max(3, longest + 1));
}

function codeBlock(content) {
  const fence = fenceFor(content);
  return `${fence}text\n${content}\n${fence}`;
}

// report: { kind, text, app } as returned by validateReport.
export function buildBody(report) {
  const parts = [MARKER, codeBlock(wrapLines(report.text)), '', '#### Sent from the app', ''];

  const lines = Object.entries(APP_FIELDS)
    .filter(([key]) => typeof report.app?.[key] === 'string' && report.app[key].length > 0)
    .map(([key, label]) => `${label.padEnd(10)}${cleanLine(report.app[key])}`);
  if (lines.length > 0) {
    parts.push(codeBlock(lines.join('\n')));
  } else {
    parts.push('No app details were sent.');
  }

  parts.push(
    '',
    '<sub>Sent anonymously from the in-app bug button through the Reverie feedback relay. ' +
      'The report is shown as plain text, with long lines wrapped.</sub>',
  );
  return parts.join('\n');
}

export function buildLabels(kind) {
  return ['from-app', KINDS[kind].label];
}
