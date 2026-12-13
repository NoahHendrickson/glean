#!/usr/bin/env node
'use strict';
// glean's benchmark. See bench/README.md.
//
//   node bench/bench.cjs run        measure a glean and compare it with the baseline
//   node bench/bench.cjs baseline   measure one several times: a new baseline and its noise
//   node bench/bench.cjs compare    judge a saved result against a baseline again
//   node bench/bench.cjs analyze    score a captured pass again
//   node bench/bench.cjs table      results side by side, for comparing settings
//   node bench/bench.cjs selftest   check the measuring itself; needs no GPU

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const compare = require('./lib/compare.cjs');
const scene = require('./lib/scene.cjs');

const BENCH = __dirname;
const CACHE = path.join(BENCH, '.cache');

const USAGE = `glean benchmark

  node bench/bench.cjs run [options]         One pass, compared with the baseline.
  node bench/bench.cjs baseline [options]    Several passes of one build: writes the
                                             baseline and how far its passes disagreed.
  node bench/bench.cjs compare <result.json> Judge a saved result again.
  node bench/bench.cjs analyze <pass folder> Score a captured pass again (clips kept).
  node bench/bench.cjs table <folders...>    Results side by side: bit rate and quality
                                             in the easy and the hard stretch.
  node bench/bench.cjs selftest [--glean]    Check the analysis on software-encoded
                                             clips; --glean adds glean's own writers.

Options for run and baseline:
  --glean <glean.exe>   The build to measure (default: the glean that is running).
  --recorder <name>     glean (default), nvidia (Instant Replay) or off.
  --suite <name>        standard (default: one scenario, about 90 seconds on screen)
                        or full (two scenarios, about 2.5 minutes).
  --label <text>        Name for the result folder.
  --bitrate <mbps>      The recorder's bit rate setting (default 150).
  --set <key>=<value>   Any other glean.toml setting for the recorder under test,
                        e.g. --set video.rate_control=quality --set video.quality=28.
                        Repeat it for more.
  --replay-only         The short pass for comparing settings: no recording-off run
                        and no start/stop recording. About 45 seconds on screen.
  --baseline <file>     Baseline to compare with or write
                        (default: bench/baselines/<this PC>.json).
  --runs <n>            baseline only: passes to run back to back (default 3).
  --from <folder...>    baseline only: build it from passes already run.
  --no-compare          run only: measure, don't judge.
  --keep-clips          Keep the recorded clips (about 0.6 GB a pass).
  --pause-nvidia        Switch NVIDIA Instant Replay off for the run, and back on after.
  --force               Run even though the PC looks in use.
  --hz <n>              The display's refresh rate (default 240).
  --gpu <n>             nvidia-smi index of the card (default 0).

Exit code: 0 no regression, 1 a regression or a hard limit, 2 the run can't be
trusted or compared, 3 the benchmark declined to start.
`;

const FLAGS = new Set(['no-compare', 'keep-clips', 'pause-nvidia', 'force', 'keep', 'help']);

function parse(argv) {
    const options = { _: [] };
    for (let i = 0; i < argv.length; i++) {
        const arg = argv[i];
        if (!arg.startsWith('--')) {
            options._.push(arg);
            continue;
        }
        const name = arg.slice(2);
        const key = name.replace(/-(.)/g, (_, letter) => letter.toUpperCase());
        if (FLAGS.has(name)) {
            options[key] = true;
        } else if (name === 'set' && i + 1 < argv.length) {
            (options.set = options.set || []).push(argv[++i]);
        } else if (name === 'from') {
            options.from = [];
            while (i + 1 < argv.length && !argv[i + 1].startsWith('--')) options.from.push(argv[++i]);
        } else if (i + 1 < argv.length && !argv[i + 1].startsWith('--')) {
            options[key] = argv[++i];
        } else {
            options[key] = true;
        }
    }
    return options;
}

const log = message => console.log(`[${new Date().toTimeString().slice(0, 8)}] ${message}`);

function stamp() {
    const now = new Date();
    const two = n => String(n).padStart(2, '0');
    return `${now.getFullYear()}${two(now.getMonth() + 1)}${two(now.getDate())}-${two(now.getHours())}${two(now.getMinutes())}${two(now.getSeconds())}`;
}

const baselineFile = options => path.resolve(options.baseline || path.join(BENCH, 'baselines', `${os.hostname().toLowerCase()}.json`));

function readBaseline(file) {
    return fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, 'utf8')) : null;
}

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
    differs('recorder', result.target.kind, baseline.target.kind);
    differs('replay-only pass', Boolean(result.replayOnly), Boolean(baseline.replayOnly));
    return reasons;
}

// Judges a result, writes its report and returns the exit code.
function report(result, dir, options) {
    const file = baselineFile(options);
    let baseline = options.noCompare ? null : readBaseline(file);
    const notes = [...result.notes];
    let incomparableWith = [];
    if (baseline) {
        incomparableWith = incomparable(result, baseline);
        if (incomparableWith.length) {
            notes.push(`not compared with ${path.relative(process.cwd(), file)}: ${incomparableWith.join('; ')}`);
            baseline = null;
        } else {
            if (result.env.driver !== baseline.env.driver) notes.push(`the baseline was taken on driver ${baseline.env.driver}, this run on ${result.env.driver}`);
            // A pass is judged on the scenarios it ran.
            const ran = new Set(Object.keys(result.metrics).map(key => key.split('.')[0]));
            baseline = { ...baseline, metrics: Object.fromEntries(Object.entries(baseline.metrics).filter(([key]) => ran.has(key.split('.')[0]))) };
        }
    }
    const verdict = compare.judge(result.metrics, baseline);
    const text = compare.markdown({ ...result, notes }, verdict, baseline);
    fs.writeFileSync(path.join(dir, 'report.md'), text + '\n');
    fs.writeFileSync(path.join(dir, 'verdict.json'), JSON.stringify({ verdict: verdict.verdict, summary: verdict.summary, missing: verdict.missing, baseline: baseline ? file : null, notes, rows: verdict.rows }, null, 2) + '\n');

    console.log('');
    const s = verdict.summary;
    const headline = !result.valid ? 'NOT USABLE' : verdict.verdict === 'pass' ? 'PASS' : verdict.verdict === 'fail' ? 'FAIL' : 'NOT COMPARED';
    console.log(`${headline}: ${s.regression} worse, ${s.changed} changed, ${s.gate} over a hard limit, ${s.improvement} better, ${s.ok} within noise`);
    for (const note of notes) console.log(`  note: ${note}`);
    for (const row of verdict.rows) {
        if (!['gate', 'regression', 'changed', 'improvement'].includes(row.verdict)) continue;
        const was = row.baseline === null ? '' : ` (baseline ${compare.format(row.baseline)}, tolerance ${compare.format(row.tolerance)})`;
        console.log(`  ${row.verdict.padEnd(11)} ${row.key} = ${compare.format(row.value)} ${row.unit}${was}`);
    }
    for (const key of verdict.missing) console.log(`  missing     ${key}`);
    console.log(`Report: ${path.join(dir, 'report.md')}`);
    if (!result.valid || incomparableWith.length) return 2;
    return verdict.verdict === 'fail' ? 1 : 0;
}

function liveOptions(options, label) {
    const run = require('./lib/run.cjs');
    const suite = options.suite || 'standard';
    if (!run.SUITES[suite]) throw new run.Refusal(`Unknown suite "${suite}" (standard or full)`);
    const recorder = options.recorder || 'glean';
    if (!['glean', 'nvidia', 'off'].includes(recorder)) throw new run.Refusal(`Unknown recorder "${recorder}" (glean, nvidia or off)`);
    if (options.glean === true) throw new run.Refusal('--glean needs the path to a glean.exe');
    // Settings for the recorder under test, as glean.toml keys.
    const overrides = {};
    for (const entry of options.set || []) {
        const at = entry.indexOf('=');
        if (at < 1) throw new run.Refusal(`--set takes <table>.<key>=<value>, got "${entry}"`);
        const text = entry.slice(at + 1);
        overrides[entry.slice(0, at)] = /^-?\d+(\.\d+)?$/.test(text) ? Number(text) : text === 'true' ? true : text === 'false' ? false : text;
    }
    if (options.bitrate !== undefined) {
        if (!/^\d+$/.test(String(options.bitrate))) throw new run.Refusal('--bitrate takes a whole number of Mbps');
        overrides['video.bitrate_mbps'] = Number(options.bitrate);
    }
    const replayOnly = Boolean(options.replayOnly);
    if (replayOnly && recorder === 'off') throw new run.Refusal('--replay-only needs a recorder');
    return {
        overrides, replayOnly, ownSettings: replayOnly || Object.keys(overrides).length > 0,
        suite, recorder, label: options.label || label, glean: options.glean, force: Boolean(options.force), pauseNvidia: Boolean(options.pauseNvidia),
        keepClips: Boolean(options.keepClips), gpu: Number(options.gpu || 0), hz: Number(options.hz || 240), nvidiaFolder: options.nvidiaFolder,
    };
}

function begin(live) {
    const run = require('./lib/run.cjs');
    const ctx = run.prepare(live);
    ctx.profile = run.profileWith(live.overrides);
    ctx.target = run.target(ctx, live);
    run.assertFree(ctx, live);
    return ctx;
}

async function commandRun(options) {
    const run = require('./lib/run.cjs');
    const live = liveOptions(options, 'run');
    if (live.ownSettings && !options.baseline && !options.noCompare) {
        log('this run uses its own settings, so it is measured and not compared with the baseline');
        options.noCompare = true;
    }
    const ctx = begin(live);
    const dir = path.join(BENCH, 'results', `${stamp()}-${live.label}`);
    log(`measuring ${ctx.target.path || 'no recorder'}; results in ${dir}`);
    await run.session(ctx, live, log, () => run.capture(ctx, dir, live, log));
    const result = await run.score(dir, ctx.sceneData, live, log);
    return report(result, dir, options);
}

function writeBaseline(results, dir, options) {
    const usable = results.filter(result => result.valid);
    for (const result of results.filter(entry => !entry.valid)) log(`left out, not usable: ${result.label} (${result.notes.join('; ')})`);
    if (!usable.length) throw new Error('A baseline needs at least one usable pass');
    const first = usable[0];
    for (const result of usable.slice(1)) {
        const reasons = incomparable(result, first);
        if (reasons.length) throw new Error(`These passes don't belong in one baseline: ${reasons.join('; ')}`);
    }
    const baseline = {
        schema: 1, createdAt: new Date().toISOString(), runs: usable.length, suite: first.suite,
        replayOnly: Boolean(first.replayOnly), target: first.target, env: first.env, profile: first.profile, tool: first.tool,
        metrics: compare.statistics(usable.map(result => result.metrics)),
    };
    const noise = [
        `# Noise: ${usable.length} passes of ${baseline.target.kind} ${baseline.target.version || ''} on ${baseline.env.machine}`, '',
        `${baseline.createdAt}. ${baseline.env.gpu}, driver ${baseline.env.driver}, ${baseline.env.display.width}x${baseline.env.display.height} at ${baseline.env.display.hz} Hz.`, '',
        usable.length < 3
            ? `**Only ${usable.length} pass${usable.length === 1 ? '' : 'es'}: the noise is not measured yet.** Tolerances below are mostly the metrics' floors. Add passes with "baseline --from".`
            : 'Each metric over passes of one unchanged build.',
        `Tolerance is how far a later run may move before it is flagged: the largest of the metric's floor, ${compare.SIGMAS} standard deviations, and the whole range seen here.`, '',
        compare.noiseMarkdown(baseline), '',
    ].join('\n');
    fs.writeFileSync(path.join(dir, 'baseline.json'), JSON.stringify(baseline, null, 2) + '\n');
    fs.writeFileSync(path.join(dir, 'noise.md'), noise);
    const file = baselineFile(options);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.copyFileSync(path.join(dir, 'baseline.json'), file);
    fs.copyFileSync(path.join(dir, 'noise.md'), file.replace(/\.json$/, '') + '.noise.md');
    log(`baseline of ${usable.length} passes written to ${file}`);
    log(`noise table: ${file.replace(/\.json$/, '')}.noise.md`);
    return 0;
}

async function commandBaseline(options) {
    if (options.from) {
        if (!options.from.length) throw new Error('--from needs one or more pass folders');
        const results = options.from.map(dir => JSON.parse(fs.readFileSync(path.join(dir, 'result.json'), 'utf8')));
        const dir = path.join(BENCH, 'results', `${stamp()}-${options.label || 'baseline'}`);
        fs.mkdirSync(dir, { recursive: true });
        return writeBaseline(results, dir, options);
    }
    const run = require('./lib/run.cjs');
    const live = liveOptions(options, 'baseline');
    if (live.ownSettings && !options.baseline) {
        throw new run.Refusal('A baseline on settings of its own needs a file of its own: add --baseline <file>.');
    }
    const runs = Number(options.runs || 3);
    if (!Number.isInteger(runs) || runs < 1) throw new run.Refusal('--runs must be 1 or more');
    const ctx = begin(live);
    const dir = path.join(BENCH, 'results', `${stamp()}-${live.label}`);
    log(`${runs} passes of ${ctx.target.path || 'no recorder'}; results in ${dir}`);
    const passes = Array.from({ length: runs }, (_, i) => path.join(dir, `pass-${i + 1}`));
    let captured = 0;
    try {
        await run.session(ctx, live, log, async () => {
            for (const pass of passes) {
                log(`pass ${captured + 1} of ${runs}`);
                await run.capture(ctx, pass, { ...live, label: `${live.label} pass ${captured + 1}` }, log);
                captured++;
            }
        });
    } catch (error) {
        if (captured < 1) throw error;
        log(`stopped after ${captured} passes: ${error.message}`);
    }
    const results = [];
    for (const pass of passes.slice(0, captured)) results.push(await run.score(pass, ctx.sceneData, live, log));
    return writeBaseline(results, dir, options);
}

function commandCompare(options) {
    if (!options._.length) throw new Error('compare needs a result.json or its folder');
    let file = path.resolve(options._[0]);
    if (fs.statSync(file).isDirectory()) file = path.join(file, 'result.json');
    return report(JSON.parse(fs.readFileSync(file, 'utf8')), path.dirname(file), options);
}

async function commandAnalyze(options) {
    if (!options._.length) throw new Error('analyze needs a pass folder');
    const run = require('./lib/run.cjs');
    const dir = path.resolve(options._[0]);
    const result = await run.score(dir, scene.load(CACHE).scene, { keepClips: true }, log);
    return report(result, dir, options);
}

function commandTable(options) {
    if (!options._.length) throw new Error('table needs one or more result folders');
    const results = options._.map(entry => {
        const file = path.resolve(entry);
        return JSON.parse(fs.readFileSync(fs.statSync(file).isDirectory() ? path.join(file, 'result.json') : file, 'utf8'));
    });
    console.log(compare.table(results));
    return 0;
}

async function commandSelftest(options) {
    const { selftest } = require('./lib/selftest.cjs');
    await selftest({ workDir: path.join(CACHE, 'selftest'), cacheDir: CACHE, withGlean: Boolean(options.glean), keep: Boolean(options.keep) });
    return 0;
}

async function main() {
    const [command, ...rest] = process.argv.slice(2);
    const options = parse(rest);
    if (!command || command === 'help' || options.help) {
        console.log(USAGE);
        return 0;
    }
    switch (command) {
        case 'run': return commandRun(options);
        case 'baseline': return commandBaseline(options);
        case 'compare': return commandCompare(options);
        case 'analyze': return commandAnalyze(options);
        case 'table': return commandTable(options);
        case 'selftest': return commandSelftest(options);
        default:
            console.error(`Unknown command "${command}"\n\n${USAGE}`);
            return 3;
    }
}

main().then(code => { process.exitCode = code; }, error => {
    const refused = error.constructor && error.constructor.name === 'Refusal';
    console.error(refused ? `Not started: ${error.message}` : error.stack || error.message);
    process.exitCode = refused ? 3 : 2;
});
