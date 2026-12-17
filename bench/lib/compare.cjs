'use strict';
// Baselines, noise bands and verdicts.
//
// A baseline is several runs of one build: each metric's median, and how
// much it moved between runs that should have agreed. A later run is
// judged against that:
//
//   tolerance = max(the metric's floor, 3 x the baseline's standard
//                   deviation, the baseline's whole range)
//
// A metric that moves the wrong way by more than its tolerance is a
// regression; the right way, an improvement. Gates (playable file, sound
// within reach of picture, ...) hold whatever the baseline says.

const { describe } = require('./metrics.cjs');
const { COVERED_DB } = require('./quality.cjs');
const { mean, sd, median, round } = require('./tools.cjs');

const SIGMAS = 3;

// Per-metric statistics over several results' `metrics` maps.
function statistics(runs) {
    const stats = {};
    const keys = new Set(runs.flatMap(run => Object.keys(run)));
    for (const key of [...keys].sort()) {
        const values = runs.map(run => run[key]).filter(value => typeof value === 'number');
        if (!values.length) continue;
        stats[key] = {
            median: round(median(values), 4), mean: round(mean(values), 4), sd: round(sd(values), 4),
            min: round(Math.min(...values), 4), max: round(Math.max(...values), 4), n: values.length, values,
        };
    }
    return stats;
}

function tolerance(key, base) {
    const { floor = 0 } = describe(key);
    if (!base || base.n < 2) return floor;
    return Math.max(floor, SIGMAS * base.sd, base.max - base.min);
}

// One row per metric: its value, the baseline's, and the verdict.
//   'gate'         outside a hard limit
//   'regression'   worse than the baseline by more than the tolerance
//   'improvement'  better by more than the tolerance
//   'changed'      a 'same' metric that moved by more than the tolerance
//   'ok'           within the tolerance
//   'new'          no baseline value to compare with
//   'info'         reported, not judged
// `recorder` is the kind the result measured. For Instant Replay the
// recorder's own process rows are optional: results from before they were
// sampled have none, and a run whose process changed drops them.
function judge(metrics, baseline, recorder = null) {
    const rows = [];
    for (const key of Object.keys(metrics).sort()) {
        const value = metrics[key];
        if (typeof value !== 'number') continue;
        const spec = describe(key);
        const base = baseline && baseline.metrics ? baseline.metrics[key] : null;
        const row = { key, label: spec.label, unit: spec.unit, value, baseline: base ? base.median : null, delta: null, tolerance: null, verdict: 'info' };
        if (spec.gate && ((spec.gate.min !== undefined && value < spec.gate.min) || (spec.gate.max !== undefined && value > spec.gate.max))) {
            row.verdict = 'gate';
            row.limit = spec.gate;
        } else if (spec.better && !base) {
            row.verdict = 'new';
        } else if (spec.better) {
            row.delta = round(value - base.median, 4);
            row.tolerance = round(tolerance(key, base), 4);
            const moved = Math.abs(row.delta) > row.tolerance;
            if (!moved) row.verdict = 'ok';
            else if (spec.better === 'same') row.verdict = 'changed';
            else row.verdict = (row.delta > 0) === (spec.better === 'higher') ? 'improvement' : 'regression';
        }
        rows.push(row);
    }
    // Metrics the baseline has and this run lacks would otherwise vanish silently.
    const missing = baseline && baseline.metrics
        ? Object.keys(baseline.metrics).filter(key => describe(key).better && !describe(key).optional && typeof metrics[key] !== 'number'
            && !(recorder === 'nvidia' && /\.cost\.recorder/.test(key)))
        : [];
    const count = verdict => rows.filter(row => row.verdict === verdict).length;
    const failed = count('gate') + count('regression') + count('changed') + missing.length > 0;
    return {
        rows, missing,
        summary: { gate: count('gate'), regression: count('regression'), changed: count('changed'), improvement: count('improvement'), ok: count('ok'), new: count('new') },
        verdict: failed ? 'fail' : baseline ? 'pass' : 'no-baseline',
    };
}

// "AV1, 120 fps, 150 Mbps, 20 s replay", plus any extra settings.
function describeProfile(profile) {
    const extra = Object.entries(profile.set || {}).map(([key, value]) => `${key}=${value}`);
    return [profile.codec.toUpperCase(), `${profile.fps} fps`, `${profile.bitrateMbps} Mbps`, `${profile.replaySeconds} s replay`, ...extra].join(', ');
}

// "e 12 · e 14 · m 96 · h 150": the replay's bit rate second by second,
// each marked with its stretch of the scene (easy, hard, mixed).
const bySecond = bitrate => bitrate.perSecond.map(second => `${second.stretch[0]} ${Math.round(second.mbps)}`).join(' · ');

// What a result's recorded run says about where the bits went, or null.
function bitrateOf(result, scenario) {
    const recorded = result.scenarios && result.scenarios[scenario] && result.scenarios[scenario].recorded;
    return recorded && recorded.replay && recorded.replay.bitrate && recorded.replay.bitrate.perSecond.length ? recorded.replay.bitrate : null;
}

// Only scored replays have a fit. Older results have just the file tag.
function matrixNotes(result, warningsOnly = false) {
    const notes = [];
    for (const [name, scenario] of Object.entries(result.scenarios || {})) {
        const matrix = scenario.recorded?.replay?.quality?.matrix;
        if (!matrix) continue;
        const { measured, tagged, weights } = matrix;
        const label = value => value === 'bt709' ? 'BT.709' : value === 'bt601' ? 'BT.601' : value;
        const tag = ['smpte170m', 'bt470bg'].includes(tagged) ? 'bt601' : tagged;
        let warning = '';
        if (measured === 'unclear') warning = ' The matrix is unclear, so there is no matched score.';
        else if (tag && measured !== tag) warning = " The file's colors don't match its label. Players may show shifted colors.";
        if (warningsOnly && !warning) continue;
        const fit = !warningsOnly && weights ? ` (RGB weights ${weights.join(', ')})` : '';
        notes.push(`${name}: measured ${label(measured)}${fit}, tagged ${label(tagged) || 'unknown'}.${warning}`);
    }
    return notes;
}

// A target's recorder. Results and baselines taken before the rename to
// Reverie (bench/baselines/dolores-2.json, say) call it glean.
const kindOf = target => (target.kind === 'glean' ? 'reverie' : target.kind);

// Why a result and a baseline can't be compared, if they can't.
function incomparable(result, baseline) {
    const reasons = [];
    const differs = (what, a, b) => { if (JSON.stringify(a) !== JSON.stringify(b)) reasons.push(`${what}: baseline ${JSON.stringify(b)}, this run ${JSON.stringify(a)}`); };
    differs('machine', result.env.machine, baseline.env.machine);
    differs('GPU', result.env.gpu, baseline.env.gpu);
    differs('display', result.env.display, baseline.env.display);
    differs('recorder settings', result.profile, baseline.profile);
    differs('scene', result.tool.sceneSha256, baseline.tool.sceneSha256);
    differs('GPU loads', result.tool.loads, baseline.tool.loads);
    differs('run timing', result.tool.timing, baseline.tool.timing);
    differs('recorder', kindOf(result.target), kindOf(baseline.target));
    differs('replay-only pass', Boolean(result.replayOnly), Boolean(baseline.replayOnly));
    return reasons;
}

// PASS, FAIL, NOT COMPARED, or NOT USABLE for a pass that can't be trusted.
const headline = (valid, verdict) => (!valid ? 'NOT USABLE' : verdict.verdict === 'pass' ? 'PASS' : verdict.verdict === 'fail' ? 'FAIL' : 'NOT COMPARED');

// Judges a result against a baseline, or against none (`baseline` null).
// Returns the verdict, the notes to show with it, the baseline as it was
// used (null when the two can't be compared) and whether they could be.
function assess(result, baseline, baselineName) {
    const notes = [...result.notes, ...(result.covered || []), ...matrixNotes(result)];
    let reasons = [];
    if (baseline) {
        reasons = incomparable(result, baseline);
        if (reasons.length) {
            notes.push(`not compared with ${baselineName}: ${reasons.join('; ')}`);
            baseline = null;
        } else {
            for (const warning of baseline.matrixWarnings || []) notes.push(`baseline: ${warning}`);
            // Baselines taken before covers were looked for can hold one.
            if (Object.entries(baseline.metrics).some(([key, stats]) => key.endsWith('.quality.hudPsnrY') && stats.median < COVERED_DB)) {
                notes.push('baseline: something covered the static text, so its picture scores are too low');
            }
            if (result.env.driver !== baseline.env.driver) notes.push(`the baseline was taken on driver ${baseline.env.driver}, this run on ${result.env.driver}`);
            // A pass is judged on the scenarios it ran.
            const ran = new Set(Object.keys(result.metrics).map(key => key.split('.')[0]));
            baseline = { ...baseline, metrics: Object.fromEntries(Object.entries(baseline.metrics).filter(([key]) => ran.has(key.split('.')[0]))) };
        }
    }
    const verdict = judge(result.metrics, baseline, result.target ? result.target.kind : null);
    return { verdict, notes, baseline, comparable: reasons.length === 0, headline: headline(result.valid, verdict) };
}

// A baseline from passes of one build, and the report of how far they
// disagreed. Passes that can't be trusted, or whose
// picture was covered, are left out and returned in `left`.
function baselineOf(results) {
    const clean = result => result.valid && !result.covered?.length;
    const usable = results.filter(clean);
    const left = results.filter(result => !clean(result));
    if (!usable.length) throw new Error('A baseline needs at least one usable pass');
    const first = usable[0];
    for (const result of usable.slice(1)) {
        const reasons = incomparable(result, first);
        if (reasons.length) throw new Error(`These passes don't belong in one baseline: ${reasons.join('; ')}`);
    }
    const baseline = {
        schema: 1, createdAt: new Date().toISOString(), runs: usable.length, suite: first.suite, replayOnly: Boolean(first.replayOnly),
        target: first.target, env: first.env, profile: first.profile, tool: first.tool,
        metrics: statistics(usable.map(result => result.metrics)),
        matrixWarnings: [...new Set(usable.flatMap(result => matrixNotes(result, true)))],
    };
    const noise = [
        `# Noise: ${usable.length} passes of ${baseline.target.kind} ${baseline.target.version || ''} on ${baseline.env.machine}`, '',
        `${baseline.createdAt}. ${baseline.env.gpu}, driver ${baseline.env.driver}, ${baseline.env.display.width}x${baseline.env.display.height} at ${baseline.env.display.hz} Hz. ${describeProfile(baseline.profile)}.`, '',
        usable.length < 3
            ? `**Only ${usable.length} pass${usable.length === 1 ? '' : 'es'}: the noise is not measured yet.** Tolerances below are mostly the metrics' floors. Add passes with "baseline --from".`
            : 'Each metric over passes of one unchanged build.',
        `Tolerance is how far a later run may move before it is flagged: the largest of the metric's floor, ${SIGMAS} standard deviations, and the whole range seen here.`, '',
        ...baseline.matrixWarnings.map(warning => `- Note: ${warning}\n`),
        noiseMarkdown(baseline), '',
    ].join('\n');
    return { baseline, noise, left };
}

const format = value => {
    if (value === null || value === undefined) return '';
    const size = Math.abs(value);
    return size >= 100 ? value.toFixed(1) : size >= 1 ? value.toFixed(2) : value.toFixed(4).replace(/0+$/, '0');
};

const MARK = { gate: 'LIMIT', regression: 'WORSE', changed: 'CHANGED', improvement: 'better', ok: 'ok', new: 'new', info: '' };

// The short report: verdict, what moved, then every metric by scenario.
function markdown(result, verdict, baseline) {
    const lines = [];
    const target = result.target;
    lines.push(`# Reverie benchmark: ${result.label}`, '');
    lines.push(`- **Target:** ${target.kind} ${target.version || ''} (${target.path || 'no recorder'}${target.sha256 ? `, SHA-256 ${target.sha256.slice(0, 16)}...` : ''})`);
    lines.push(`- **Profile:** ${describeProfile(result.profile)}`);
    lines.push(`- **Machine:** ${result.env.machine}, ${result.env.gpu}, driver ${result.env.driver}, ${result.env.display.width}x${result.env.display.height} at ${result.env.display.hz} Hz`);
    lines.push(`- **Run:** ${result.startedAt}, suite ${result.suite}${result.replayOnly ? ', replay only' : ''}, ${result.minutes} min`);
    if (baseline) {
        lines.push(`- **Baseline:** ${baseline.target.kind} ${baseline.target.version || ''} on ${baseline.env.machine}, ${baseline.runs} runs from ${baseline.createdAt}`);
    } else {
        lines.push('- **Baseline:** none; nothing was compared');
    }
    lines.push('');
    const s = verdict.summary;
    lines.push(`## Verdict: ${headline(result.valid, verdict)}`, '');
    lines.push(`${s.regression} worse, ${s.changed} changed, ${s.gate} over a hard limit, ${s.improvement} better, ${s.ok} within noise, ${s.new} without a baseline value.`, '');
    for (const note of result.notes || []) lines.push(`- Note: ${note}`);
    if (result.notes && result.notes.length) lines.push('');
    const flagged = verdict.rows.filter(row => ['gate', 'regression', 'changed', 'improvement'].includes(row.verdict));
    if (flagged.length || verdict.missing.length) {
        lines.push('## What moved', '', '| | Metric | Baseline | This run | Change | Tolerance |', '|---|---|---:|---:|---:|---:|');
        for (const row of flagged) {
            const limit = row.limit ? `limit ${[row.limit.min, row.limit.max].filter(v => v !== undefined).join(' to ')}` : format(row.tolerance);
            lines.push(`| ${MARK[row.verdict]} | \`${row.key}\` ${row.label} | ${format(row.baseline)} | ${format(row.value)} ${row.unit} | ${row.delta === null ? '' : (row.delta > 0 ? '+' : '') + format(row.delta)} | ${limit} |`);
        }
        for (const key of verdict.missing) lines.push(`| MISSING | \`${key}\` ${describe(key).label} | ${format(baseline.metrics[key].median)} | not measured | | |`);
        lines.push('');
    }
    const scenarios = [...new Set(verdict.rows.map(row => row.key.split('.')[0]))];
    for (const scenario of scenarios) {
        lines.push(`## ${scenario}`, '', '| Metric | This run | Baseline | Change | Tolerance | |', '|---|---:|---:|---:|---:|---|');
        for (const row of verdict.rows.filter(entry => entry.key.startsWith(`${scenario}.`))) {
            const name = row.key.slice(scenario.length + 1);
            lines.push(`| \`${name}\` ${row.label} | ${format(row.value)} ${row.unit} | ${format(row.baseline)} | ${row.delta === null ? '' : (row.delta > 0 ? '+' : '') + format(row.delta)} | ${format(row.tolerance)} | ${MARK[row.verdict]} |`);
        }
        lines.push('');
        const bitrate = bitrateOf(result, scenario);
        if (bitrate) lines.push(`Bit rate of the replay, second by second, in Mbps (e easy, h hard, m both): ${bySecond(bitrate)}`, '');
        const added = result.scenarios && result.scenarios[scenario] && result.scenarios[scenario].processesOverOff;
        if (added && Object.keys(added).length) {
            // Sorted here: an object lists names made of digits first.
            const moves = Object.entries(added).sort((x, y) => y[1] - x[1])
                .map(([name, value]) => `${name} ${value > 0 ? '+' : ''}${value}`);
            lines.push(`CPU each process used over recording off, in cores (moves of 0.005 or more): ${moves.join(', ')}`, '');
        }
    }
    return lines.join('\n');
}

// Results side by side, for comparing recorder settings: where the bits
// went and what the picture got for them, in the easy stretch and the hard.
function table(results) {
    const lines = ['| Run | Settings | Mbps | Busiest second | Easy: Mbps | Easy: VMAF | Easy: PSNR | Hard: Mbps | Hard: VMAF | Hard: worst 5% | Hard: PSNR | Hard: dark PSNR | Unique fps | NVENC % |',
        '|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|'];
    const seconds = [];
    const picture = [];
    for (const result of results) {
        const scenario = Object.keys(result.scenarios)[0];
        const cell = name => format(result.metrics[`${scenario}.${name}`]);
        const recorded = result.scenarios[scenario].recorded;
        const mode = recorded && recorded.log && recorded.log.encoder && recorded.log.encoder.rateControl;
        const name = `${result.label}${result.valid ? '' : ' (not usable)'}`;
        lines.push(`| ${name} | ${result.target.kind} ${result.target.version || ''}: ${describeProfile(result.profile)}${mode ? ` (${mode})` : ''} | ` +
            ['quality.bitrateMbps', 'quality.peakSecondMbps', 'easy.bitrateMbps', 'easy.vmaf', 'easy.psnrY', 'hard.bitrateMbps', 'hard.vmaf', 'hard.vmafP05',
                'hard.psnrY', 'hard.darkPsnrY', 'smooth.uniqueFps', 'cost.encoderPct'].map(cell).join(' | ') + ' |');
        for (const note of matrixNotes(result)) picture.push(`- ${name}: ${note}`);
        for (const cover of result.covered || []) picture.push(`- ${name}: ${cover}`);
        const bitrate = bitrateOf(result, scenario);
        if (bitrate) seconds.push(`- ${name}: ${bySecond(bitrate)}`);
    }
    if (picture.length) lines.push('', ...picture);
    if (seconds.length) lines.push('', 'Bit rate of each replay, second by second, in Mbps (e easy, h hard, m both):', '', ...seconds);
    return lines.join('\n');
}

// The noise table: how far each judged metric moved across runs of one build.
function noiseMarkdown(baseline) {
    const lines = ['| Metric | Median | SD | Min | Max | Tolerance |', '|---|---:|---:|---:|---:|---:|'];
    for (const [key, stats] of Object.entries(baseline.metrics)) {
        const spec = describe(key);
        if (!spec.better) continue;
        lines.push(`| \`${key}\` ${spec.label} | ${format(stats.median)} ${spec.unit} | ${format(stats.sd)} | ${format(stats.min)} | ${format(stats.max)} | ${format(tolerance(key, stats))} |`);
    }
    return lines.join('\n');
}

module.exports = { statistics, tolerance, judge, assess, baselineOf, markdown, table, describeProfile, format, SIGMAS };
