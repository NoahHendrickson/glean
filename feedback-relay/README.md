# Reverie feedback relay

A small Vercel Function that turns bug reports and feedback from the app's
in-app bug button into GitHub issues. The app never talks to GitHub and the
person never logs in: the app posts the report here, and the relay creates the
issue with a GitHub token it keeps as a server-side secret.

- Production URL: `https://reverie-feedback.vercel.app/api/feedback`
- Vercel project: `reverie-feedback` in the personal scope (`noahhendricksons-projects`)
- Deploys are manual (`vercel deploy --prod`); the project is not connected to Git.

Layout:

```
api/feedback.js     the function (thin adapter)
lib/relay.js        request handling, in order: method, type, size, JSON, validation, config, limits, GitHub
lib/validate.js     body validation
lib/format.js       cleaning, title, body, labels, the body marker
lib/ratelimit.js    per-caller limit, IP handling
lib/daily.js        daily cap: one report at a time, the floor, UTC days
lib/deadline.js     the one deadline per request
lib/github.js       the GitHub REST calls, including the daily count
test/               unit tests (node:test, GitHub mocked)
```

No dependencies. Node 24.

## Contract

`POST /api/feedback` with `Content-Type: application/json`:

```json
{
  "kind": "bug",
  "text": "what the person typed",
  "app": {
    "version": "0.4.6",
    "os": "Windows 11 26300",
    "gpu": "NVIDIA GeForce RTX 5090",
    "display": "2560x1440 at 240 Hz",
    "settings": "AV1, 120 fps, High, Max: Auto (300 Mbps), 1 min buffer on the SSD"
  }
}
```

- `kind`: `"bug"` or `"feedback"`, exactly.
- `text`: required string, at most 4000 characters as received after
  trimming (counted in Unicode code points, so an emoji is one character).
  It must not be empty after the cleaning below and trimming, so a text of
  only invisible characters is refused as empty.
- `app`: optional object. Each field is optional and a string of at most 200
  characters as received, before anything is collapsed or removed.
  `null` for `app` or for a field, and an empty or all-space string, mean
  "absent": accepted, and left out of the issue. This leniency is part of the
  contract. Newlines inside a field are flattened to spaces.
- Any other field, at the top level or in `app`, is refused.
- The body must be at most 16 KB (16384 bytes). This is checked from
  `Content-Length` and again while reading, before anything is parsed.

Responses are JSON (`Content-Type: application/json; charset=utf-8`), except
where noted:

| Status | Body | When |
| --- | --- | --- |
| 201 | `{"ok": true, "number": 123, "url": "https://github.com/.../issues/123"}` | Issue created. |
| 201 | `{"ok": true}`, no `number` and no `url` | Issue created, but GitHub's answer had no usable issue number. The app treats any 201 as sent and shows no link when there is none. (Added in fix pass 4; before, this case was a 502.) |
| 400 | `{"ok": false, "error": "<short sentence>"}` | Bad body: wrong kind, empty or long text, unknown or long fields, not JSON, not UTF-8, wrong `Content-Type`, over 16 KB. |
| 405 | `{"ok": false, "error": "Only POST is accepted."}` and `Allow: POST, OPTIONS` | Any method but POST and OPTIONS. |
| 204 | no body, `Allow: POST, OPTIONS` | OPTIONS. This is part of the contract: OPTIONS is answered, not refused. No CORS headers: the caller is a desktop app, not a browser. |
| 429 | `{"ok": false, "error": "..."}` and `Retry-After: <seconds>` | Too many from this address, or the day's cap is reached. |
| 429 | Vercel's own body, not the relay's shape. Seen on 14 Dec 2026: `{"error": {"code": "429", "message": "Too Many Requests", "id": "..."}}`. Its `Content-Type` and whether it sends `Retry-After` were not checked. | The Vercel Firewall rule (below) stopped a caller that is hammering the endpoint. A well-behaved app hits the function's own JSON 429 first. |
| 502 | `{"ok": false, "error": "..."}` | GitHub refused the request or could not be reached; the day's count could not be taken (nothing is created then); or the request ran out of time (see Time limit). |
| 503 | `{"ok": false, "error": "The relay is not configured yet."}` | No `GITHUB_TOKEN`, or `GITHUB_REPO` is not `owner/name`. |
| 500 | `{"ok": false, "error": "Something went wrong in the relay."}` | An unexpected error. Should not happen. |

Validation runs before the configuration check, so a bad body is a 400 even
while the relay has no token. No response ever contains the token, GitHub's
error body or a stack trace.

A 502 can mean the issue was created anyway (when GitHub's answer was lost).
The app can offer to try again; a rare duplicate is the cost.

The app should treat any 429 as "slow down" and not rely on its body, which
is the relay's shape in one case and Vercel's in the other: use `Retry-After`
when present, and wait about 10 minutes when it is not.

## The issue it creates

- Repository: `GITHUB_REPO`, default `NoahHendrickson/reverie`.
- Title: `Bug: <first line>` or `Feedback: <first line>`. The first non-empty
  line is cut at 80 characters, at a word boundary when there is one in the
  second half, and `...` marks the cut.
- Body: a hidden marker line, `<!-- reverie-feedback-relay -->`, then the
  person's text in a code block, then a "Sent from the app" section with the
  `app` fields that were given (also in a code block), then a one-line note
  that it came from the in-app button. The daily cap counts issues by the
  marker and by the account that created them, so do not remove the marker
  from an issue's body (an issue edited that way stops counting).
- Labels: `from-app` plus `bug` or `feedback`. If GitHub answers 422 and its
  error is clearly about labels (an entry in `errors` with `resource: Label`,
  `field: labels` or `field: label`), the relay creates the labels and tries again. A label
  counts as available only when GitHub answers 201, or 422 with an error
  whose `code` is `already_exists`; any other answer or failure means
  "labels unavailable", and the relay goes straight to creating the issue
  without labels. If GitHub still rejects the labels on the retry, it also
  creates the issue without labels. Once the request's deadline has passed,
  no further attempt is made and the answer is the timeout 502. Any other 422 (a bad field, or GitHub refusing
  the issue as spam) is a 502 straight away. Each retry follows a definite
  refusal; a creation whose outcome is unknown (timeout, dropped connection)
  is never repeated. The log line has `"labelled": false` when labels were
  not applied. Today the repository has `bug` but not `from-app` or
  `feedback`. The exact shapes of GitHub's 422 answers (for missing labels
  and for a label that exists) have not been checked against the real API.
- When GitHub answers 201 without a positive whole issue number, the issue
  exists: the relay answers 201 `{"ok": true}` with no number or link, logs
  `created_unconfirmed`, and the issue counts for the daily cap. The URL in
  the answer is always built from `GITHUB_REPO` and the number; GitHub's own
  `html_url` is never passed through.

## How the text is made harmless

Everything in the request comes from an anonymous caller and lands on a public
tracker, so the relay assumes the worst of every field.

1. **Cleaning.** All strings are made well-formed Unicode (lone surrogates
   become U+FFFD), line endings become `\n`, tabs become spaces, and these
   are removed: C0/C1 control characters (except tab and newline), every
   Unicode format character (category Cf: bidirectional marks, overrides
   and isolates, zero-width spaces and joiners, the word joiner and
   invisible operators, the soft hyphen, the byte order mark and the tag
   characters), the whole tag block U+E0000 to U+E007F, the Hangul
   fillers U+115F, U+1160, U+3164 and U+FFA0, the variation selectors
   U+FE00 to U+FE0D and U+E0100 to U+E01EF, and the combining grapheme
   joiner U+034F. The text and emoji presentation selectors U+FE0E and
   U+FE0F are kept, but only one directly after a character that is neither
   a selector nor whitespace; any other is removed. This applies to the
   text, the title and every app field, so text cannot be hidden or shown
   reversed by these characters. The costs: emoji joined with a zero-width
   joiner (such as some family and job emoji) fall apart into their parts;
   scripts that use the zero-width non-joiner lose it; the flags of
   England, Scotland and Wales show as a plain black flag; and rare variant
   forms of some East Asian characters fall back to the standard form. The
   braille blank U+2800 is left alone: it is a visible blank cell. The
   title's own zero-width spaces (point 5) are added after cleaning.
2. **The text and the app fields go inside fenced code blocks.** GitHub
   renders code blocks as literal text: `@name` and `@org/team` do not
   notify anyone, `#12`, `GH-12`, `owner/repo#12` and issue URLs are not
   linked and do not add "mentioned this" events to other issues, keywords
   like "fixes #12" do nothing (they only act from pull requests and commits
   anyway), and HTML, images, links, headings and tables are shown as text.
3. **The text cannot close its code block.** The fence is made of more
   backticks than the longest run of backticks in the content, and in
   Markdown only a fence at least as long closes the block.
4. **Long lines are wrapped** at 100 characters (at a space after the
   line's indentation when possible, otherwise a hard cut that keeps the
   indentation and never splits a character), and runs of more than
   two blank lines are shortened, so the block does not scroll far sideways.
   The app fields are single lines of at most 200 characters.
5. **The title is plain text, and the relay changes these things in it.**
   Newlines, control and invisible characters (point 1) and runs of spaces
   are removed. Then a
   zero-width space (invisible) goes after every `@` and every `#`, inside
   `GH-12`, between `:` and `//` (any scheme, any case), after `www` (any
   case) before a dot, and after every 6 hex digits in a run of 7 or more.
   Backticks become straight quotes. The title reads the same.

   Not changed: bare domains such as `example.com`, schemes without `//`
   such as `mailto:`, and full-width look-alikes such as U+FF20 for `@`.
   Ordinary words that contain a 7-letter hex run, such as "feedback", get
   an invisible separator too; that is accepted.

   **Not verified:** how GitHub renders issue titles, and whether it links
   any of what is left, has not been checked against the real site (it needs
   a token and a real issue). The tests only check that the patterns above
   are broken up. See "Check with the first real report" below.

The tests in `test/format.test.js` feed a body full of mentions, references,
issue URLs, fences, HTML, images and very long lines through `buildBody` and
check that none of it ends up outside a code block.

## Abuse limits

Three layers, each with honest limits:

1. **Per caller, in the function: 5 per hour** (`RATE_LIMIT_PER_HOUR`),
   sliding window, keyed by the full IPv4 address or the IPv6 /64. Refusals
   are a JSON 429 with `Retry-After`. Only requests with a valid body count,
   and they count when the relay is configured, whether or not GitHub then
   succeeds. Limit: the counts live in the memory of one function instance.
   With Fluid compute one instance serves many requests, so in practice this
   holds for a quiet endpoint, but a new or second instance starts from zero.
2. **Per caller, at the edge: the Vercel Firewall rule** "Feedback relay
   per-IP limit" on this project: 10 requests to `/api/feedback` per IP per
   10 minutes, fixed window. This one is shared across instances and runs
   before the function, so a flood does not even invoke it. Hobby allows one
   such rule per project and a window of at most 10 minutes. Its 429 has
   Vercel's own body (see the answer table), not the relay's. Counters are
   per Vercel region.
3. **Per day, for everyone: 50 issues** (`DAILY_CAP`, at most 100), reset at
   00:00 UTC. GitHub is the record. Before each issue the relay lists the
   issues created by the token's own account and updated after 23:59:59 the
   evening before (GitHub's `since` means "after", so it asks from a second
   early), newest created first, page by page, and counts those created at
   or after 00:00 UTC whose body starts with the relay's marker, leaving out
   pull requests. The token's account is read once per instance with
   `GET /user`; if it cannot be read, the relay fails closed like any other
   failed count. It does not depend on labels, so issues whose
   labels were dropped or that were created by the unlabelled fallback still
   count. It reads at most 5 pages: 500 issues and pull requests created
   today by the token's own account. Past that the count fails closed (502,
   `count_failed`).
   - **Fail closed:** if the count cannot be taken (GitHub errors, rate
     limits, unreachable, out of time), the relay answers 502 and creates
     nothing.
   - **One report at a time per instance, start to finish:** a report
     counts, and if there is room creates its issue, before the next report
     in that instance may count. Two reports in one instance can never both
     take the last place.
   - **A floor for GitHub's lag:** after a confirmed creation (a 201 from
     GitHub) the instance sets its floor for that UTC day to the larger of
     GitHub's count and the current floor, plus one, and from then on uses
     the larger of the floor and GitHub's count, for the same UTC day only.
     An uncertain creation (timeout, dropped connection, GitHub 502 or 504)
     raises nothing and is never retried; the next count finds the issue or
     does not.
   - A full day is refused with `Retry-After` set to the time left until the
     counted day ends at 00:00 UTC.
   - **Best effort across instances:** each instance runs its own queue and
     floor, so two instances can each create at 49 of 50, and an instance
     does not see another's issues until GitHub's list shows them. A creation
     that straddles midnight can land on either day. The realistic overshoot
     is a few issues: about one per instance that is busy at the moment the
     cap is reached, plus whatever other instances create in the seconds
     before GitHub's list shows the new issues. On a quiet endpoint, served
     by one instance, there is none.
   - Only issues created by the token's own account count (the list is
     asked with `creator`, and each entry's `user.login` is checked too), so
     other people cannot use up the day by opening issues with the marker.
     The owner's own hand-written issues come from the same account but do
     not count, because they lack the marker.

There is no durable store of its own. Vercel's first-party stores on the
Hobby plan (Edge Config, Blob) are not built for counters that change on
every request, and the Redis-style stores come from the Marketplace (Upstash
and others) and need accepting a provider's terms, so none was added. If the owner adds one later, the
per-caller limit in `lib/ratelimit.js` is the part to move into it.

## Time limit

The whole request has one deadline of 10 seconds (`REQUEST_DEADLINE_MS` in
`lib/relay.js`), well under the function's `maxDuration` in `vercel.json`. It covers reading the request body, waiting for the daily-cap
queue, every GitHub call and reading every GitHub answer. When it runs out,
the relay answers the JSON 502 and logs the request, rather than letting the
host cut it off with its own error.

## Logs

One JSON line per request in the function logs (`vercel logs`), with the time,
method, status, outcome (`created`, `created_unconfirmed`, `invalid`, `too_large`, `method`,
`options`, `not_configured`, `limited_caller`, `limited_daily`,
`count_failed`, `timeout` with the `step` it was at (`queue`, `count` or
`create`), `github_refused`,
`github_unreachable`, `error`), the kind, the length of the text, the number
of app fields, `counted` (GitHub's own count of today's relay issues, before
the instance's floor, whenever the count was taken), the issue number,
GitHub's status code when it refused, and the IP cut to /24 (IPv4) or /48
(IPv6). The text itself and the full IP are never
logged.

## Environment variables

| Name | Required | Default | Meaning |
| --- | --- | --- | --- |
| `GITHUB_TOKEN` | yes, to switch it on | none | Fine-grained token with Issues read and write on the one repository. Without it the relay answers 503. |
| `GITHUB_REPO` | no | `NoahHendrickson/reverie` | `owner/name` of the repository that gets the issues. |
| `RATE_LIMIT_PER_HOUR` | no | `5` | Reports per caller per hour (1 to 1000). |
| `DAILY_CAP` | no | `50` | Issues per UTC day for everyone (1 to 100). |

Changing a variable takes effect on the next deployment.

## Tests

```
npm test
```

Runs `node --test test/*.test.js`. No install step. GitHub is replaced by a
mock in every test, and the global `fetch` is replaced by one that throws, so
no test can reach the real API.

## Deploy

From this folder, with the Vercel CLI logged in:

```
vercel link --project reverie-feedback --scope noahhendricksons-projects --yes   # once per checkout
vercel deploy --prod
```

`vercel link` writes `.vercel/` and may write a `.env.local` with a
short-lived Vercel token; both are ignored by Git and by deploys.

## Switch it on (first time)

1. On GitHub: Settings, Developer settings, Personal access tokens,
   Fine-grained tokens, Generate new token.
   - Resource owner: the account that owns the repository.
   - Repository access: Only select repositories, and pick only the app's
     repository.
   - Permissions: Repository permissions, Issues: Read and write. (Metadata:
     Read-only is added automatically.) Nothing else. The relay also reads
     the token's own account (`GET /user`), which GitHub documents as needing
     no permission.
   - Expiration: your choice; note the date, the relay stops (502) when it
     expires.
2. On Vercel: project `reverie-feedback`, Settings, Environment Variables, add
   `GITHUB_TOKEN` with the token as its value, for Production, marked
   Sensitive. Or from this folder: `vercel env add GITHUB_TOKEN production --sensitive`.
3. Redeploy so the variable is picked up: Deployments, the latest production
   deployment, Redeploy; or `vercel deploy --prod` from this folder.
4. Send one test report from the app and go through "Check with the first
   real report" below.

## Check with the first real report

These could not be checked without a token and a real issue:

1. **The title.** Send a report whose first line holds `@` and `#`
   references, a URL, `www.` and a long hex string, and check on the issue
   page, in the issue list and in the notification e-mail that nothing in the
   title is linked, highlighted as code or mentions anyone, and that it reads
   normally.
2. **The body.** Check that the text and the app details show as plain text
   in code blocks and that the marker line does not show.
3. **Labels.** Check that `from-app` and `bug` or `feedback` are on the issue
   and that the log line says `"labelled": true`. If GitHub creates missing
   labels by itself, the relay's own label creation is simply never used.
4. **The daily count.** Send a second report on the same UTC day and read
   its log line: `counted` must be at least 1. If it is 0, the count is not
   finding the relay's own issues (the `creator` filter, the login check or
   the marker does not match GitHub's real answers), and the daily cap is
   not being enforced beyond each instance's own floor. Remove the token
   until that is understood. A `count_failed` means the token cannot read
   its own account (`GET /user`) or list the repository's issues. GitHub's
   REST docs say `GET /user` works with fine-grained tokens and needs no
   permissions, and the login is in the public answer; this has not been
   checked with a real token.

## Rotate the token

1. Generate a new fine-grained token as above.
2. In Vercel, edit `GITHUB_TOKEN` and paste the new value (or
   `vercel env rm GITHUB_TOKEN production` then `vercel env add ...`).
3. Redeploy.
4. Revoke the old token on GitHub.

If the token leaks, revoke it on GitHub first; the relay answers 502 until the
new one is deployed.

## After the repository is renamed

1. Set `GITHUB_REPO` to the new `owner/name` in Vercel (Production).
2. Redeploy.

The default in `lib/relay.js` (`DEFAULT_REPO`) is the only other place the
code names the repository (the tests and this README also mention it);
update it when convenient. A fine-grained token selects the
repository itself, not its name, so the token keeps working after a rename.
Until `GITHUB_REPO` is updated, GitHub redirects the old name. Depending on
the redirect, the issue is either still created in the renamed repository or
the relay answers 502; it does not go anywhere else. Update the variable
anyway, and do it before anyone could create a new repository at the old
name.
