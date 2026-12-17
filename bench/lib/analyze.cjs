'use strict';
// Turns what a pass left on disk into metrics.
//
// A run folder holds what the source logged (player.json, frames.bin), the
// resource samples (samples.csv, nvidia.csv), the recorder's log and
// `run.json`, which names the clips. Nothing here needs the GPU or the
// recorder: any pass can be scored again later, on any machine.
//
// Two kinds of bad news are kept apart. Something wrong with the PC (the
// source was covered, another program was encoding) is a `problem`: the
// pass can't be trusted and is not judged. Something wrong with what the
// recorder did (no clip, a clip that won't decode, a source slowed down
// while it recorded) is a metric with a hard limit: the pass is judged,
// and fails.

const fs = require('node:fs');
const path = require('node:path');
const clip = require('./clip.cjs');
const compare = require('./compare.cjs');
const reverielog = require('./reverielog.cjs');
const measure = require('./measure.cjs');
const quality = require('./quality.cjs');
const scene = require('./scene.cjs');
const { METRICS } = require('./metrics.cjs');
const { round } = require('./tools.cjs');

// Smoothness, sync and (when asked) quality of one clip.
async function analyzeClip(file, { player, sceneData, workDir, expectedStep, withQuality }) {
    const info = await clip.probe(file);
    const { frames, bytes, errors } = await clip.readFrames(file);
    const fps = Math.round(info.video.fps);
    const result = {
        info,
        playable: errors === '' ? 1 : 0,
        decodeErrors: errors.slice(0, 500),
        frames,
        bitrateMbps: round((bytes * 8) / info.video.durationS / 1e6, 2),
        bitrate: measure.bitrate(frames, fps),
        smooth: measure.smoothness(frames, player, fps, expectedStep),
        sync: info.audio.length ? measure.sync(frames, await clip.readAudio(file)) : { clicks: 0 },
    };
    if (withQuality) {
        result.quality = await quality.score(file, frames, sceneData, workDir, { ...quality.window(frames, fps), tagged: info.video.colorSpace });
    }
    return result;
}

// Scores one run folder. Returns its metrics (grouped names, no scenario
// prefix yet), any reasons the run can't be trusted, what covered the
// picture, and details.
async function analyzeRun(runDir, sceneData) {
    const run = JSON.parse(fs.readFileSync(path.join(runDir, 'run.json'), 'utf8'));
    const player = clip.readPlayer(runDir);
    const scenario = run.scenario;
    const health = measure.sourceHealth(player, scenario.expectFps, run.inFront);
    const problems = [...health.problems];
    const covered = [];
    const metrics = {};
    const details = { mode: run.mode, title: scenario.title || scenario.name };
    // The registry in metrics.cjs is the list of what is reported: of
    // `values`, the numbers it names for this group are kept.
    const put = (group, values) => {
        for (const [name, value] of Object.entries(values || {})) {
            if (typeof value === 'number' && METRICS[`${group}.${name}`]) metrics[`${group}.${name}`] = value;
        }
    };

    const spent = measure.cost(runDir, player, run.recorder ? run.recorder.name : null);
    // Instant Replay's process is found when it starts; if another one held
    // its encoder by the end, the process rows describe the wrong program.
    if (run.recorder && run.recorder.process && run.recorder.process.changed) {
        for (const key of Object.keys(spent)) if (key.startsWith('recorder')) delete spent[key];
        details.processChanged = run.recorder.process.changed;
    }
    details.cost = spent;
    // Too few readings in the window (a sampler that stopped early) would
    // pass the moment they cover off as the whole window.
    // A window under a second (a source that stalled between its marks) has
    // too few readings to judge at all.
    if (spent.samplesDue !== undefined && spent.samplesDue < 2) problems.push(`the measured window was under a second (${spent.samplesDue} readings were due)`);
    for (const [kind, count] of [['GPU', spent.samples], ['system', spent.systemSamples]]) {
        if (spent.samplesDue && !(count >= 0.8 * spent.samplesDue)) problems.push(`only ${count} complete ${kind} readings of ${spent.samplesDue} due were taken in the measured window`);
    }
    if (run.mode === 'off') {
        put('off', spent);
        // With nothing recording, a slow source or a busy encoder is the PC's doing.
        if (health.missedSeconds) problems.push(`with nothing recording, the source missed ${scenario.expectFps} fps in ${health.missedSeconds} of ${health.seconds} s`);
        if (spent.encoderSessions > 0) problems.push('a video encoder session was open while nothing was recording');
        return { metrics, problems, covered, details };
    }
    // With the recorder running they are the recorder's, and are judged.
    put('cost', { ...spent, sourceMissedSeconds: health.missedSeconds });
    // Its window refused these commands; the clips they ask for are judged below.
    if (health.undelivered.length) details.undelivered = health.undelivered;

    const base = { player, sceneData, expectedStep: scenario.expectedStep };
    // A clip that is missing or can't be read is a result (not playable),
    // not a reason to lose the rest of the pass.
    const read = async (kind, file, options) => {
        try {
            if (!file) throw new Error('no clip was saved');
            return await analyzeClip(file, options);
        } catch (error) {
            metrics[`${kind}.playable`] = 0;
            details[kind] = { failed: error.message };
            return null;
        }
    };
    const replay = scenario.save ? await read('replay', run.clips.replay, { ...base, workDir: path.join(runDir, 'quality'), withQuality: true }) : null;
    if (replay) {
        put('quality', { ...replay.quality, bitrateMbps: replay.bitrateMbps, peakSecondMbps: replay.bitrate.peakSecondMbps });
        for (const name of scene.STRETCHES) put(name, { ...replay.quality.stretches[name], bitrateMbps: replay.bitrate.stretches[name] });
        const { coveredFrames, coveredRanges, stretches } = replay.quality;
        if (coveredFrames) {
            const times = coveredRanges.map(([start, end]) => `${start}–${end} s`).join(', ');
            const affected = scene.STRETCHES.filter(name => stretches[name]?.coveredFrames).map(name => `${name} stretch`);
            covered.push(`something covered the static text for ${coveredFrames} frames at ${times} in the clip. The picture scores are too low for the ${['whole picture', ...affected].join(' and ')}, except those without the top right corner`);
        }
        put('smooth', replay.smooth);
        put('sync', replay.sync);
        put('replay', { playable: replay.playable, ...measure.replayBounds(replay.frames, player, replay.info, 'save') });
        details.replay = { info: replay.info, smooth: replay.smooth, sync: replay.sync, quality: replay.quality, bitrate: replay.bitrate, decodeErrors: replay.decodeErrors };
        if (replay.info.video.width !== sceneData.width || replay.info.video.height !== sceneData.height) {
            problems.push(`the replay is ${replay.info.video.width}x${replay.info.video.height}, not the scene's size`);
        }
    }
    // A recording is judged when the run's recorder takes a start and a
    // stop; Instant Replay is sent neither. Not decided from what the source
    // logged: a run cut short before its recording still owes one. (Runs
    // saved before `records` was written are told by the recorder's name.)
    const takesRecord = run.recorder && (run.recorder.records ?? run.recorder.name !== 'nvidia');
    const recordAsked = scenario.record && takesRecord;
    const recording = recordAsked ? await read('recording', run.clips.recording, { ...base, withQuality: false }) : null;
    if (recording) {
        put('recording', {
            playable: recording.playable, ...recording.sync, ...recording.smooth,
            ...measure.recordingBounds(recording.frames, player, recording.info, 'record-start', 'record-stop'),
        });
        details.recording = { info: recording.info, smooth: recording.smooth, sync: recording.sync, decodeErrors: recording.decodeErrors };
    }

    // A pass captured before the rename to Reverie has glean.log.
    const logFile = ['reverie.log', 'glean.log'].map(name => path.join(runDir, name)).find(file => fs.existsSync(file));
    if (logFile) {
        const log = reverielog.read(logFile);
        put('health', { ...(log.health || {}), logErrors: log.errors.length, logWarnings: log.warnings.length, ...buffers(log, scenario) });
        details.log = { ...log, saved: undefined, tail: undefined };
        if (log.rejected) problems.push("the recorder rejected the benchmark's settings and ran on its defaults");
    }
    return { metrics, problems, covered, details };
}

// How long Reverie had two capture buffers free in the saved replay, worked
// out from the frames it threw away. With two free it takes the newest frame
// and throws away the other one waiting, if the display showed one: at most
// one a tick, so the source's rate less the recording's, up to the
// recording's rate. With one free (thrift.rs, from 0.5.1) it takes the
// first, and throws one away at each of its 4 checks a second. Assumes the
// display showed every frame of the source, as the benchmark's own scene
// does at its expected rate. No share before 0.5.1, which had no one-buffer
// mode, nor unless two free would throw away well over the checks' 4 a
// second. The share moves GPU use, power and the compositor's cost by more
// than the noise, so it is reported beside them.
const CHECKS_PER_SECOND = 4;
const FIRST_WITH_ONE_BUFFER = [0, 5, 1];
const compareVersions = (a, b) => a[0] - b[0] || a[1] - b[1] || a[2] - b[2];
function buffers(log, scenario) {
    if (!log.held || !(log.held.seconds > 0)) return {};
    const thrownPerSecond = log.held.thrown / log.held.seconds;
    const out = { thrownPerSecond: round(thrownPerSecond, 1) };
    const fps = log.encoder ? log.encoder.fps : NaN;
    const withTwo = Math.min(scenario.expectFps - fps, fps);
    const version = /^(\d+)\.(\d+)\.(\d+)/.exec(log.version || '');
    const since = version && compareVersions(version.slice(1).map(Number), FIRST_WITH_ONE_BUFFER) >= 0;
    if (since && withTwo > 4 * CHECKS_PER_SECOND) {
        const share = (thrownPerSecond - CHECKS_PER_SECOND) / (withTwo - CHECKS_PER_SECOND);
        out.twoBuffersPct = round(100 * Math.min(1, Math.max(0, share)), 0);
    }
    return out;
}

// Joins a scenario's recording-off run and recorder run: adds the
// scenario's name to every metric and what recording cost over off.
function combine(name, off, recorded) {
    const metrics = {};
    for (const part of [off, recorded]) {
        if (!part) continue;
        for (const [key, value] of Object.entries(part.metrics)) metrics[`${name}.${key}`] = value;
    }
    if (off && recorded) {
        const a = off.metrics;
        const b = recorded.metrics;
        const over = (to, from, digits = 2) => {
            if (typeof a[`off.${from}`] === 'number' && typeof b[`cost.${from}`] === 'number') {
                metrics[`${name}.cost.${to}`] = round(b[`cost.${from}`] - a[`off.${from}`], digits);
            }
        };
        over('gpuPctOverOff', 'gpuPct');
        over('gpuPowerWOverOff', 'gpuPowerW', 1);
        over('systemCpuPctOverOff', 'systemCpuPct');
        over('gpuMemoryMiBOverOff', 'gpuMemoryMiB', 0);
        over('dwmCpuCoresOverOff', 'dwmCpuCores', 4);
        over('dwmGpu3dPctOverOff', 'dwmGpu3dPct');
        over('dwmGpuDedicatedMiBOverOff', 'dwmGpuDedicatedMiB', 0);
        // Memory available to programs, which recording takes away from.
        if (typeof a['off.availableMiB'] === 'number' && typeof b['cost.availableMiB'] === 'number') {
            metrics[`${name}.cost.availableMiBDropOverOff`] = round(a['off.availableMiB'] - b['cost.availableMiB'], 0);
        }
        const loss = (to, from) => {
            if (a[`off.${from}`] > 0 && typeof b[`cost.${from}`] === 'number') {
                metrics[`${name}.cost.${to}`] = round((100 * (a[`off.${from}`] - b[`cost.${from}`])) / a[`off.${from}`], 2);
            }
        };
        loss('fpsLossPct', 'sourceFps');
        loss('low1LossPct', 'sourceLow1Fps');
    }
    return metrics;
}

// What each process used over recording off, in cores, by name: the
// processes that moved by 0.005 cores or more, largest first. Both lists
// are to 4 places, so the change is too (which also takes away the
// floating-point error of the subtraction) before it is held to the cut. Names where
// the added system CPU went, and the outlier when it jumps. Null when either
// run has no processes.csv (passes before it was added).
function processesOverOff(off, recorded) {
    const a = off && off.details.cost.processCores;
    const b = recorded && recorded.details.cost.processCores;
    if (!a || !b) return null;
    // Own properties only: a process may be called "constructor".
    const of = (list, name) => (Object.hasOwn(list, name) ? list[name] : 0);
    const added = [];
    for (const name of new Set([...Object.keys(a), ...Object.keys(b)])) {
        const change = round(of(b, name) - of(a, name), 4);
        if (Math.abs(change) >= 0.005) added.push([name, round(change, 3)]);
    }
    return Object.fromEntries(added.sort((x, y) => y[1] - x[1]));
}

// Turns a captured pass (run.cjs's `capture`) into `result.json`. It runs
// after the PC has been handed back, and can be run again later on a pass
// whose clips were kept.
async function score(passDir, sceneData, options, log) {
    const captured = JSON.parse(fs.readFileSync(path.join(passDir, 'pass.json'), 'utf8'));
    const metrics = {};
    const scenarios = {};
    const notes = [];
    // A covered picture spoils the picture scores, not the cost or the
    // motion, so the pass stays usable. It can't enter a baseline.
    const covered = [];
    let version = null;
    for (const [name, dirs] of Object.entries(captured.runs)) {
        log(`scoring ${name}`);
        const off = dirs.off ? await analyzeRun(path.join(passDir, dirs.off), sceneData) : null;
        const recorded = dirs.recorded ? await analyzeRun(path.join(passDir, dirs.recorded), sceneData) : null;
        Object.assign(metrics, combine(name, off, recorded));
        scenarios[name] = { title: (recorded || off).details.title, off: off ? off.details : null, recorded: recorded ? recorded.details : null };
        const added = processesOverOff(off, recorded);
        if (added) scenarios[name].processesOverOff = added;
        for (const part of [off, recorded]) {
            for (const problem of part ? part.problems : []) notes.push(`${name}: ${problem}`);
            for (const cover of part ? part.covered : []) covered.push(`${name}: ${cover}`);
        }
        if (recorded && recorded.details.log && recorded.details.log.version) version = recorded.details.log.version;
    }
    const { runs, ...header } = captured;
    const result = {
        ...header, target: { ...captured.target, version: version || captured.target.version || null },
        valid: notes.length === 0, notes, covered, metrics, scenarios,
    };
    fs.writeFileSync(path.join(passDir, 'result.json'), JSON.stringify(result, null, 2) + '\n');
    // Clips are large (about 0.6 GB a pass). They are kept when asked, and
    // whenever they are the evidence: the pass can't be trusted, or a hard
    // limit is broken (a clip that won't decode, say).
    const broken = compare.judge(metrics, null).summary.gate > 0;
    if (!options.keepClips && result.valid && !broken) {
        for (const entry of fs.readdirSync(passDir, { withFileTypes: true })) {
            if (!entry.isDirectory()) continue;
            for (const sub of ['clips', 'recorder', 'quality']) fs.rmSync(path.join(passDir, entry.name, sub), { recursive: true, force: true });
        }
    }
    return result;
}

module.exports = { analyzeClip, analyzeRun, buffers, combine, processesOverOff, score };
