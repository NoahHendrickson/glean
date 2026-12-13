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
function judge(metrics, baseline) {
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
        ? Object.keys(baseline.metrics).filter(key => describe(key).better && typeof metrics[key] !== 'number')
        : [];
    const count = verdict => rows.filter(row => row.verdict === verdict).length;
    const failed = count('gate') + count('regression') + count('changed') + missing.length > 0;
    return {
        rows, missing,
        summary: { gate: count('gate'), regression: count('regression'), changed: count('changed'), improvement: count('improvement'), ok: count('ok'), new: count('new') },
        verdict: failed ? 'fail' : baseline ? 'pass' : 'no-baseline',
    };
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
    lines.push(`# glean benchmark: ${result.label}`, '');
    lines.push(`- **Target:** ${target.kind} ${target.version || ''} (${target.path || 'no recorder'}${target.sha256 ? `, SHA-256 ${target.sha256.slice(0, 16)}...` : ''})`);
    lines.push(`- **Profile:** ${result.profile.codec.toUpperCase()}, ${result.profile.fps} fps, ${result.profile.bitrateMbps} Mbps, ${result.profile.replaySeconds} s replay`);
    lines.push(`- **Machine:** ${result.env.machine}, ${result.env.gpu}, driver ${result.env.driver}, ${result.env.display.width}x${result.env.display.height} at ${result.env.display.hz} Hz`);
    lines.push(`- **Run:** ${result.startedAt}, suite ${result.suite}, ${result.minutes} min`);
    if (baseline) {
        lines.push(`- **Baseline:** ${baseline.target.kind} ${baseline.target.version || ''} on ${baseline.env.machine}, ${baseline.runs} runs from ${baseline.createdAt}`);
    } else {
        lines.push('- **Baseline:** none; nothing was compared');
    }
    lines.push('');
    const s = verdict.summary;
    const headline = verdict.verdict === 'pass' ? 'PASS' : verdict.verdict === 'fail' ? 'FAIL' : 'NOT COMPARED';
    lines.push(`## Verdict: ${headline}`, '');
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
    }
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

module.exports = { statistics, tolerance, judge, markdown, noiseMarkdown, format, SIGMAS };
