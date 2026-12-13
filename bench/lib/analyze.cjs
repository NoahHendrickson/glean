'use strict';
// Turns one run's files into metrics.
//
// A run folder holds what the source logged (player.json, frames.bin), the
// resource samples (samples.csv, nvidia.csv), the recorder's log and
// `run.json`, which names the clips. Nothing here needs the GPU or the
// recorder: any run folder can be scored again later, on any machine.

const fs = require('node:fs');
const path = require('node:path');
const clip = require('./clip.cjs');
const measure = require('./measure.cjs');
const quality = require('./quality.cjs');
const scene = require('./scene.cjs');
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
        result.quality = await quality.score(file, frames, sceneData, workDir, quality.window(frames, fps));
    }
    return result;
}

// What the recorder's own log says about the session.
function gleanLog(text) {
    const lines = text.split(/\r?\n/);
    const find = pattern => {
        for (const line of lines) {
            const match = pattern.exec(line);
            if (match) return match;
        }
        return null;
    };
    const health = { ticks: 0, newFrames: 0, repeats: 0, lateTicks: 0, skips: 0, encoderStarts: 0, pipelineRestarts: 0, audioLate: 0, audioDrift: 0, audioLost: 0 };
    const pattern = /health: video (\d+) ticks \((\d+) new frames, (\d+) repeats, (\d+) late, (\d+) skips\), (\d+) encoder starts, (\d+) pipeline restarts; audio (\d+) late buffers, (\d+) drift fixes, (\d+) captures lost/;
    for (const line of lines) {
        const match = pattern.exec(line);
        if (!match) continue;
        Object.keys(health).forEach((key, i) => { health[key] += Number(match[i + 1]); });
    }
    const version = find(/glean ([\d.]+\S*) starting/);
    // "..., 150 Mbps, AV1", or from builds with rate-control modes
    // "..., 300 Mbps ceiling, quality 28 rate control, AV1".
    const encoder = find(/starting encoder (\d+)x(\d+) @ (\d+) fps, (\d+) Mbps(?: ceiling)?(?:, (.+) rate control)?, ([^,]+)$/);
    const tuning = find(/(NVENC \w+: .+)$/);
    const capture = lines.filter(line => / capture: /.test(line)).map(line => line.replace(/^.*? capture: /, ''));
    const lockWaits = lines.map(line => /drain avg ([\d.]+) ms, max ([\d.]+) ms/.exec(line)).filter(Boolean);
    return {
        version: version ? version[1] : null,
        encoder: encoder ? { width: Number(encoder[1]), height: Number(encoder[2]), fps: Number(encoder[3]), mbps: Number(encoder[4]), rateControl: encoder[5] || null, codec: encoder[6].trim() } : null,
        tuning: tuning ? tuning[1] : null,
        capture,
        health,
        drainMaxMs: lockWaits.length ? Math.max(...lockWaits.map(match => Number(match[2]))) : null,
        settingsRejected: lines.some(line => /settings: .*doesn't load/.test(line)),
        errors: lines.filter(line => /^\S+ \S+ ERROR /.test(line)),
        // A hotkey another program holds says nothing about recording, and
        // depends on what else is running.
        warnings: lines.filter(line => /^\S+ \S+ WARN /.test(line) && !/ WARN\s+(hotkey |tray: showing a problem: .*already used)/.test(line)),
        saved: lines.map(line => / saved (.+\.mp4)\s*$/.exec(line)).filter(Boolean).map(match => match[1]),
    };
}

// Scores one run folder. Returns its metrics (grouped names, no scenario
// prefix yet), any reasons the run can't be trusted, and details.
async function analyzeRun(runDir, sceneData) {
    const run = JSON.parse(fs.readFileSync(path.join(runDir, 'run.json'), 'utf8'));
    const player = clip.readPlayer(runDir);
    const scenario = run.scenario;
    const problems = measure.sourceHealth(player, scenario.expectFps);
    const metrics = {};
    const details = { mode: run.mode };
    const put = (group, values, names) => {
        for (const name of names || Object.keys(values)) {
            if (typeof values[name] === 'number') metrics[`${group}.${name}`] = values[name];
        }
    };

    const spent = measure.cost(runDir, player, run.recorder ? run.recorder.name : null);
    if (run.mode === 'off') {
        put('off', spent, ['gpuPct', 'gpuPowerW', 'systemCpuPct', 'sourceFps', 'sourceLow1Fps', 'sourceP99Ms']);
        if (spent.encoderSessions > 0) problems.push('an encoder session was open while recording was off');
        return { metrics, problems, details: { ...details, cost: spent } };
    }
    put('cost', spent, ['gpuPct', 'encoderPct', 'gpuPowerW', 'gpuClockMHz', 'systemCpuPct', 'sourceFps', 'sourceLow1Fps', 'sourceP99Ms',
        'sourceLateFrames', 'recorderCpuCores', 'recorderWorkingMiB', 'recorderPrivateMiB', 'recorderGpu3dPct', 'recorderGpuEncodePct', 'recorderGpuCopyPct']);
    details.cost = spent;
    if (spent.encoderSessions !== null && Math.abs(spent.encoderSessions - 1) > 0.01) {
        problems.push(`expected one encoder session, saw ${spent.encoderSessions} on average`);
    }

    const base = { player, sceneData, expectedStep: scenario.expectedStep };
    // A clip that can't be read at all is a result (not playable), not a
    // reason to lose the rest of the pass.
    const read = async (kind, file, options) => {
        try {
            return await analyzeClip(file, options);
        } catch (error) {
            metrics[`${kind}.playable`] = 0;
            details[kind === 'record' ? 'recording' : kind] = { failed: error.message };
            return null;
        }
    };
    const replay = run.clips.replay ? await read('replay', run.clips.replay, { ...base, workDir: path.join(runDir, 'quality'), withQuality: true }) : null;
    if (replay) {
        put('quality', replay.quality, ['vmaf', 'vmafP05', 'vmafMin', 'psnrY', 'ssim', 'detailPsnrY', 'detailSsim', 'darkPsnrY', 'darkSsim',
            'grainPsnrY', 'grainSsim', 'hudPsnrY', 'hudSsim', 'guessedFrames']);
        metrics['quality.bitrateMbps'] = replay.bitrateMbps;
        put('quality', replay.bitrate, ['peakSecondMbps']);
        for (const name of scene.STRETCHES) {
            put(name, replay.quality.stretches[name] || {}, ['vmaf', 'vmafP05', 'psnrY', 'ssim', 'detailPsnrY', 'darkPsnrY']);
            put(name, { bitrateMbps: replay.bitrate.stretches[name] });
        }
        put('smooth', replay.smooth, ['uniqueFps', 'repeatPct', 'onCadencePct', 'longestHoldMs', 'cadenceMeanAbsMs', 'cadenceP99AbsMs',
            'tsErrorP99Ms', 'tsDriftMsPerMin', 'ptsIrregular', 'backwards', 'invalidMarkers']);
        put('sync', replay.sync, ['lagMeanMs', 'lagSdMs', 'lagLastMs', 'lagDriftMsPerMin', 'clicks']);
        metrics['replay.playable'] = replay.playable;
        put('replay', measure.replayBounds(replay.frames, player, replay.info, 'save'));
        details.replay = { info: replay.info, smooth: replay.smooth, sync: replay.sync, quality: replay.quality, bitrate: replay.bitrate, decodeErrors: replay.decodeErrors };
        if (replay.info.video.width !== sceneData.width || replay.info.video.height !== sceneData.height) {
            problems.push(`the replay is ${replay.info.video.width}x${replay.info.video.height}, not the scene's size`);
        }
    } else if (scenario.save && !run.clips.replay) {
        problems.push('no replay clip was saved');
    }
    const recording = run.clips.recording ? await read('record', run.clips.recording, { ...base, withQuality: false }) : null;
    if (recording) {
        metrics['record.playable'] = recording.playable;
        put('record', measure.recordingBounds(recording.frames, player, recording.info, 'record-start', 'record-stop'));
        put('record', recording.sync, ['lagMeanMs', 'lagLastMs']);
        put('record', recording.smooth, ['uniqueFps', 'repeatPct']);
        details.recording = { info: recording.info, smooth: recording.smooth, sync: recording.sync, decodeErrors: recording.decodeErrors };
    } else if (scenario.record && !run.clips.recording) {
        problems.push('no recording was saved');
    }

    const logFile = path.join(runDir, 'glean.log');
    if (fs.existsSync(logFile)) {
        const log = gleanLog(fs.readFileSync(logFile, 'utf8'));
        metrics['health.pipelineRestarts'] = log.health.pipelineRestarts;
        metrics['health.encoderStarts'] = log.health.encoderStarts;
        metrics['health.skips'] = log.health.skips;
        metrics['health.lateTicks'] = log.health.lateTicks;
        metrics['health.audioLost'] = log.health.audioLost;
        metrics['health.logErrors'] = log.errors.length;
        metrics['health.logWarnings'] = log.warnings.length;
        details.log = { ...log, saved: undefined };
        if (log.settingsRejected) problems.push("the recorder rejected the benchmark's settings and ran on its defaults");
    }
    return { metrics, problems, details };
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

module.exports = { analyzeClip, analyzeRun, gleanLog, combine };
