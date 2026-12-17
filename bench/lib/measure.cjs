'use strict';
// The measurements that need no reference picture: how smooth a clip is,
// how far its sound sits from its picture, whether it starts and ends
// where it should, and what recording cost the PC.

const fs = require('node:fs');
const scene = require('./scene.cjs');
const { mean, sd, median, percentile, slope, round } = require('./tools.cjs');

// Unique frames, repeats, cadence and timestamp error.
//
// Each frame's marker says which present of the source it shows, and the
// player's log says when that present happened, so every recorded frame
// maps to a moment of source time. `expectedStep` is how many presents one
// recorded frame should advance (2 for a 240 Hz source recorded at 120 fps),
// or null when the source isn't locked to the display.
function smoothness(frames, player, fps, expectedStep) {
    const period = 1 / fps;
    let previous = null;
    let transitions = 0;
    let repeats = 0;
    let onCadence = 0;
    let shortSteps = 0;
    let jumps = 0;
    let backwards = 0;
    let hold = 1;
    let longestHold = 1;
    let irregular = 0;
    const cadence = [];
    const fresh = [];
    const known = counter => player && counter < player.count;
    for (let i = 0; i < frames.length; i++) {
        const frame = frames[i];
        if (i > 0 && Math.abs(frame.pts - frames[i - 1].pts - period) > 0.0005) irregular++;
        if (!frame.marker) {
            previous = null;
            hold = 1;
            continue;
        }
        if (previous) {
            const step = frame.marker.counter - previous.marker.counter;
            transitions++;
            if (step === 0) {
                repeats++;
                hold++;
                longestHold = Math.max(longestHold, hold);
            } else {
                hold = 1;
                if (step < 0) backwards++;
                else if (expectedStep && step === expectedStep) onCadence++;
                else if (expectedStep && step < expectedStep) shortSteps++;
                else if (expectedStep) jumps++;
            }
            if (known(frame.marker.counter) && known(previous.marker.counter)) {
                const source = player.time[frame.marker.counter] - player.time[previous.marker.counter];
                cadence.push(Math.abs(source - (frame.pts - previous.pts)) * 1000);
            }
        }
        if (!previous || frame.marker.counter !== previous.marker.counter) fresh.push(frame);
        previous = frame;
    }
    const valid = frames.filter(frame => frame.marker);
    if (valid.length < 2) throw new Error('Too few readable frame markers to score smoothness');
    const span = valid[valid.length - 1].pts - valid[0].pts;

    // Timestamp error: a frame's place on the clip's timeline against the
    // moment the source showed it, over the frames with new content.
    const timed = fresh.filter(frame => known(frame.marker.counter));
    let tsP99 = null;
    let tsMax = null;
    let tsDrift = null;
    if (timed.length > 10) {
        const origin = timed[0];
        const errors = timed.map(frame =>
            ((frame.pts - origin.pts) - (player.time[frame.marker.counter] - player.time[origin.marker.counter])) * 1000);
        const centre = median(errors);
        const centred = errors.map(error => Math.abs(error - centre));
        tsP99 = percentile(centred, 99);
        tsMax = Math.max(...centred);
        tsDrift = slope(timed.map(frame => frame.pts / 60), errors);
    }
    return {
        frames: frames.length,
        invalidMarkers: frames.length - valid.length,
        uniqueFps: round((fresh.length - 1) / span),
        repeats,
        repeatPct: round((100 * repeats) / transitions),
        onCadencePct: expectedStep ? round((100 * onCadence) / transitions) : null,
        shortSteps: expectedStep ? shortSteps : null,
        jumps: expectedStep ? jumps : null,
        backwards,
        longestHoldMs: round(longestHold * period * 1000, 2),
        cadenceMeanAbsMs: cadence.length ? round(mean(cadence)) : null,
        cadenceP99AbsMs: cadence.length ? round(percentile(cadence, 99)) : null,
        tsErrorP99Ms: round(tsP99),
        tsErrorMaxMs: round(tsMax),
        tsDriftMsPerMin: round(tsDrift),
        ptsIrregular: irregular,
    };
}

// Where the bits went: each whole second of the clip, the busiest second
// anywhere in it, and each stretch of the scene (easy, hard). A second is
// named after its stretch, or 'mixed' when it straddles two.
function bitrate(frames, fps) {
    const mbps = (bytes, count) => round((bytes * 8 * fps) / count / 1e6, 2);
    const stretchOf = frame => (frame.marker ? scene.stretchOf(frame.marker.sceneIndex) : null);
    const perSecond = [];
    for (let from = 0; from + fps <= frames.length; from += fps) {
        const second = frames.slice(from, from + fps);
        const names = new Set(second.map(stretchOf).filter(Boolean));
        perSecond.push({
            mbps: mbps(second.reduce((total, frame) => total + frame.size, 0), fps),
            stretch: names.size === 1 ? [...names][0] : 'mixed',
        });
    }
    let window = 0;
    let peak = 0;
    for (let i = 0; i < frames.length; i++) {
        window += frames[i].size;
        if (i >= fps) window -= frames[i - fps].size;
        if (i >= fps - 1 && window > peak) peak = window;
    }
    const stretches = {};
    for (const name of scene.STRETCHES) {
        const own = frames.filter(frame => stretchOf(frame) === name);
        // Under half a second of a stretch says little about its rate.
        if (own.length >= fps / 2) stretches[name] = mbps(own.reduce((total, frame) => total + frame.size, 0), own.length);
    }
    return { perSecond, peakSecondMbps: frames.length >= fps ? mbps(peak, fps) : null, stretches };
}

const CLICK_RATE = 48000;
const CLICK_SAMPLES = 240;

// The click the player plays once a second (source/ClickTrack.cs).
function clickTemplate() {
    const template = new Float64Array(CLICK_SAMPLES);
    for (let i = 0; i < CLICK_SAMPLES; i++) {
        const window = 0.5 * (1 - Math.cos((2 * Math.PI * i) / (CLICK_SAMPLES - 1)));
        template[i] = window * Math.sin((2 * Math.PI * 2000 * i) / CLICK_RATE);
    }
    return template;
}

// Where the clicks sit in a track, in seconds, to a fraction of a sample.
function findClicks(samples) {
    const template = clickTemplate();
    const energy = Math.sqrt(template.reduce((total, value) => total + value * value, 0));
    const count = samples.length - CLICK_SAMPLES;
    if (count <= 0) return [];
    const score = new Float32Array(count);
    const raw = new Float32Array(count);
    let window = 0;
    for (let j = 0; j < CLICK_SAMPLES; j++) window += samples[j] * samples[j];
    for (let i = 0; i < count; i++) {
        // Skip the correlation where there is next to no signal.
        if (window > CLICK_SAMPLES * 100) {
            let dot = 0;
            for (let j = 0; j < CLICK_SAMPLES; j++) dot += samples[i + j] * template[j];
            raw[i] = dot;
            score[i] = dot / (energy * Math.sqrt(window));
        }
        window += samples[i + CLICK_SAMPLES] * samples[i + CLICK_SAMPLES] - samples[i] * samples[i];
        if (window < 0) window = 0;
    }
    const clicks = [];
    const guard = CLICK_RATE / 4;
    for (let i = 0; i < count; i++) {
        if (score[i] < 0.6) continue;
        let best = i;
        const end = Math.min(count, i + guard);
        for (let j = i; j < end; j++) if (raw[j] > raw[best]) best = j;
        let offset = 0;
        if (best > 0 && best < count - 1) {
            const curve = raw[best - 1] - 2 * raw[best] + raw[best + 1];
            if (curve < 0) offset = (0.5 * (raw[best - 1] - raw[best + 1])) / curve;
        }
        clicks.push((best + offset) / CLICK_RATE);
        i = best + guard;
    }
    return clicks;
}

// Audio lag: the picture carries the player's audio clock, and the sound
// carries a click at every whole second of it. For a moment of source
// time, lag = when the clip plays its sound - when the clip shows its
// picture. Positive: the sound is late.
//
// The absolute figure includes the source's own offsets (the playback
// device's latency, a refresh of display latency), so it is compared with
// a baseline taken on the same PC and output device, not with zero.
function sync(frames, samples) {
    const clicks = findClicks(samples);
    const fresh = frames.filter((frame, i) => frame.marker && frame.marker.audioValid &&
        (i === 0 || !frames[i - 1].marker || frames[i - 1].marker.counter !== frame.marker.counter));
    const lags = [];
    let cursor = 0;
    for (const click of clicks) {
        while (cursor < fresh.length && fresh[cursor].pts < click - 0.25) cursor++;
        const near = [];
        for (let i = cursor; i < fresh.length && fresh[i].pts <= click + 0.25; i++) near.push(fresh[i]);
        if (near.length < 8) continue;
        const closest = near.reduce((a, b) => (Math.abs(b.pts - click) < Math.abs(a.pts - click) ? b : a));
        const second = Math.round((closest.marker.audioMs + 0.5 + (click - closest.pts) * 1000) / 1000);
        const each = near.map(frame => click * 1000 + (frame.marker.audioMs + 0.5 - second * 1000) - frame.pts * 1000);
        lags.push({ time: click, lag: mean(each) });
    }
    if (!lags.length) return { clicks: 0, clicksFound: clicks.length };
    const centre = median(lags.map(entry => entry.lag));
    const kept = lags.filter(entry => Math.abs(entry.lag - centre) < 40);
    const values = kept.map(entry => entry.lag);
    return {
        clicks: kept.length,
        clicksFound: clicks.length,
        lagMeanMs: round(mean(values), 2),
        lagSdMs: round(sd(values), 2),
        lagMinMs: round(Math.min(...values), 2),
        lagMaxMs: round(Math.max(...values), 2),
        lagFirstMs: round(values[0], 2),
        lagLastMs: round(values[values.length - 1], 2),
        lagDriftMsPerMin: round(slope(kept.map(entry => entry.time / 60), values), 2),
    };
}

// How far a clip's sound runs past its picture, in ms (negative: it ends first).
function audioMinusVideoMs(info) {
    const audio = info.audio[0];
    return audio ? round((audio.startS + audio.durationS - info.video.startS - info.video.durationS) * 1000, 2) : null;
}

function sourceTimeOf(frame, player) {
    return frame && frame.marker && frame.marker.counter < player.count ? player.time[frame.marker.counter] : null;
}

function firstAndLast(frames) {
    const valid = frames.filter(frame => frame.marker);
    return [valid[0], valid[valid.length - 1]];
}

// A recording against the moments its start and stop were asked for.
//   startLatencyMs  first frame's source time - the start command. About
//                   zero when the recording opens on what was on screen.
//   endGapMs        the stop command - last frame's source time. Large
//                   and positive: the end is missing.
function recordingBounds(frames, player, info, startName, stopName) {
    const [first, last] = firstAndLast(frames);
    const start = player.events[startName];
    const stop = player.events[stopName];
    const firstTime = sourceTimeOf(first, player);
    const lastTime = sourceTimeOf(last, player);
    if (!start || !stop || firstTime === null || lastTime === null) return {};
    return {
        startLatencyMs: round((firstTime - start.time) * 1000, 2),
        endGapMs: round((stop.time - lastTime) * 1000, 2),
        durationErrorMs: round((info.video.durationS - (stop.time - start.time)) * 1000, 2),
        audioMinusVideoMs: audioMinusVideoMs(info),
    };
}

// A saved replay against the moment the save was asked for.
//   tailGapMs  the save command - last frame's source time: how much of
//              the newest footage the clip lacks.
function replayBounds(frames, player, info, saveName) {
    const [, last] = firstAndLast(frames);
    const save = player.events[saveName];
    const lastTime = sourceTimeOf(last, player);
    return {
        durationS: round(info.video.durationS, 3),
        tailGapMs: save && lastTime !== null ? round((save.time - lastTime) * 1000, 2) : null,
        audioMinusVideoMs: audioMinusVideoMs(info),
    };
}

// samples.csv, as `BenchSource sample` writes it: the system's columns,
// then these for each watched process, prefixed with its name.
// GpuDedicatedMiB (the process's own video memory) is absent from samples
// taken before the 0.5.2 comparison with NVIDIA.
const PROCESS_COLUMNS = ['CpuSec', 'WorkingMiB', 'PrivateMiB', 'Gpu3dPct', 'GpuEncodePct', 'GpuCopyPct', 'GpuDedicatedMiB'];
const sampleHeader = (...names) => ['utcMs', 'systemCpuPct', 'availableMiB', ...names.flatMap(name => PROCESS_COLUMNS.map(column => name + column))].join(',');

function readCsv(file) {
    if (!fs.existsSync(file)) return [];
    const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/).filter(Boolean);
    // A sampler that died before writing its header leaves an empty file:
    // no readings, which the coverage checks then report.
    if (!lines.length) return [];
    const header = lines.shift().split(',');
    return lines.map(line => {
        const cells = line.split(',');
        const row = {};
        header.forEach((name, i) => { row[name] = cells[i] === '' || cells[i] === undefined ? null : Number(cells[i]); });
        return row;
    });
}

const column = (rows, name) => rows.map(row => row[name]).filter(Number.isFinite);
const average = (rows, name, digits = 2) => {
    const values = column(rows, name);
    return values.length ? round(mean(values), digits) : null;
};

// The source's own frame rate between two moments of its log.
function sourceRate(player, from, to) {
    const intervals = [];
    for (let i = 1; i < player.count; i++) {
        if (player.time[i - 1] >= from && player.time[i] <= to) intervals.push((player.time[i] - player.time[i - 1]) * 1000);
    }
    if (intervals.length < 100) return {};
    const sorted = [...intervals].sort((a, b) => b - a);
    const slowest = sorted.slice(0, Math.ceil(sorted.length / 100));
    const typical = median(intervals);
    return {
        sourceFps: round(1000 / mean(intervals), 2),
        sourceLow1Fps: round(1000 / mean(slowest), 2),
        sourceP99Ms: round(percentile(intervals, 99), 3),
        sourceMaxMs: round(sorted[0], 3),
        sourceLateFrames: intervals.filter(interval => interval > typical * 1.5).length,
    };
}

// Every process's CPU between two moments (ms since 1970), from
// processes.csv (`BenchSource sample --processes`): cores by process name,
// the processes of one name added together, largest first. Interrupt and
// DPC time are "(interrupts)" and "(DPCs)". The file's readings are 2 s
// apart. A process's time is added up from one reading to the next, from
// the window's first reading, so one that exits in the window keeps what it
// used up to its last reading. One missing from the window's first reading
// but seen before it counts from its first reading in the window: what it
// used before that may have been before the window. One never seen before
// started since the reading before: it counts from zero. A process is its
// pid and start, so a later process given the same pid is another one. A
// process that starts and exits between two readings is not seen. Cores
// are kept to 4 places, and every process that used any. Null when the
// file is missing, or its readings in the window cover under 70% of it or
// leave a gap of over 5 s, counting from the window's start and to its end
// (a reading that failed writes nothing).
function processCores(file, from, to) {
    if (!fs.existsSync(file)) return null;
    const readings = new Map();
    for (const line of fs.readFileSync(file, 'utf8').split(/\r?\n/).slice(1)) {
        const cells = line.split(',');
        if (cells.length < 5) continue;
        const utcMs = Number(cells[0]);
        const seconds = Number(cells[3]);
        if (!(utcMs <= to) || !Number.isFinite(seconds)) continue;
        if (!readings.has(utcMs)) readings.set(utcMs, new Map());
        // The name is last, and may hold a comma. Interrupts and DPCs share
        // a pid and start, so the name is part of the key.
        const name = cells.slice(4).join(',');
        readings.get(utcMs).set(`${cells[1]}:${cells[2]}:${name}`, { name, seconds });
    }
    const all = [...readings.keys()].sort((a, b) => a - b);
    const times = all.filter(time => time >= from);
    if (times.length < 2) return null;
    const span = times[times.length - 1] - times[0];
    const edges = [from, ...times, to];
    if (span < 0.7 * (to - from) || edges.some((time, i) => i > 0 && time - edges[i - 1] > 5000)) return null;
    // The processes seen before the window's first reading, and each
    // process's time at the last reading in the window that listed it.
    const before = new Set(all.filter(time => time < times[0]).flatMap(time => [...readings.get(time).keys()]));
    const seen = new Map([...readings.get(times[0])].map(([key, { seconds }]) => [key, seconds]));
    const cores = new Map();
    for (const time of times.slice(1)) {
        for (const [key, { name, seconds }] of readings.get(time)) {
            const used = seen.has(key) ? seconds - seen.get(key) : before.has(key) ? 0 : seconds;
            seen.set(key, seconds);
            cores.set(name, (cores.get(name) || 0) + Math.max(0, used) / (span / 1000));
        }
    }
    const used = [...cores].map(([name, value]) => [name, round(value, 4)]).filter(([, value]) => value > 0);
    return Object.fromEntries(used.sort((a, b) => b[1] - a[1]));
}

// The nvidia-smi columns every GPU reading in the measured window needs.
const GPU_REQUIRED = ['gpuPct', 'encoderPct', 'sessions', 'memoryMiB', 'powerW'];

// What the PC spent between the run's `cost-begin` and `cost-end` events.
function cost(runDir, player, recorderName) {
    const begin = player.events['cost-begin'];
    const end = player.events['cost-end'];
    if (!begin || !end) return {};
    const inWindow = row => row.utcMs >= player.utcMs(begin.time) && row.utcMs <= player.utcMs(end.time);
    const gpu = readCsv(`${runDir}/nvidia.csv`).filter(inWindow);
    const system = readCsv(`${runDir}/samples.csv`).filter(inWindow);
    const result = {
        ...sourceRate(player, begin.time, end.time),
        gpuPct: average(gpu, 'gpuPct'),
        encoderPct: average(gpu, 'encoderPct'),
        encoderSessions: average(gpu, 'sessions'),
        gpuPowerW: average(gpu, 'powerW', 1),
        gpuClockMHz: average(gpu, 'clockMHz', 0),
        gpuMemoryMiB: average(gpu, 'memoryMiB', 0),
        systemCpuPct: average(system, 'systemCpuPct'),
        availableMiB: average(system, 'availableMiB', 0),
        // How many readings of each kind fall in the window, and how many
        // were due (both are taken every 500 ms): a sampler that died early
        // would otherwise yield averages of a moment as if of the window.
        // A GPU reading counts only if it has every number the limits and
        // the results use (nvidia-smi can answer with "[N/A]"), and a system
        // reading only if it has the PC's CPU and memory.
        samples: gpu.filter(row => GPU_REQUIRED.every(name => Number.isFinite(row[name]))).length,
        systemSamples: system.filter(row => Number.isFinite(row.systemCpuPct) && Number.isFinite(row.availableMiB)).length,
        samplesDue: Math.floor((end.time - begin.time) / 0.5),
    };
    // A watched process's columns count only if it was readable for most of
    // the window (it may have exited, or a counter may have failed); each
    // column is judged on its own, so a missing CPU reading doesn't take
    // its memory or GPU readings with it.
    const enough = (name, column) => system.length > 0 && system.filter(row => Number.isFinite(row[`${name}${column}`])).length >= 0.8 * system.length;
    const meanOf = (name, column, digits) => (enough(name, column) ? average(system, `${name}${column}`, digits) : null);
    // CPU cores a process used over the window, from its running total of
    // CPU seconds; null when that column was not readable for long enough.
    const cores = name => {
        if (!enough(name, 'CpuSec')) return null;
        const rows = system.filter(row => Number.isFinite(row[`${name}CpuSec`]));
        if (rows.length < 2) return null;
        const seconds = (rows[rows.length - 1].utcMs - rows[0].utcMs) / 1000;
        return seconds > 0 ? round((rows[rows.length - 1][`${name}CpuSec`] - rows[0][`${name}CpuSec`]) / seconds, 4) : null;
    };
    const put = (key, value) => {
        if (value !== null && value !== undefined) result[key] = value;
    };
    // The desktop compositor, sampled in every run.
    put('dwmCpuCores', cores('dwm'));
    put('dwmGpu3dPct', meanOf('dwm', 'Gpu3dPct'));
    put('dwmGpuDedicatedMiB', meanOf('dwm', 'GpuDedicatedMiB', 0));
    // Every process's CPU, by name: not a metric, but what names the
    // process behind added system CPU (analyze.cjs, `processesOverOff`).
    put('processCores', processCores(`${runDir}/processes.csv`, player.utcMs(begin.time), player.utcMs(end.time)));
    // The recorder's columns: see PROCESS_COLUMNS.
    if (recorderName) {
        put('recorderCpuCores', cores(recorderName));
        put('recorderWorkingMiB', meanOf(recorderName, 'WorkingMiB', 1));
        put('recorderPrivateMiB', meanOf(recorderName, 'PrivateMiB', 1));
        put('recorderGpu3dPct', meanOf(recorderName, 'Gpu3dPct'));
        put('recorderGpuEncodePct', meanOf(recorderName, 'GpuEncodePct'));
        put('recorderGpuCopyPct', meanOf(recorderName, 'GpuCopyPct'));
        put('recorderGpuDedicatedMiB', meanOf(recorderName, 'GpuDedicatedMiB', 0));
    }
    return result;
}

// Was the source in front and uncovered for the whole run, and for how
// many seconds was it 2% or more off its rate? The first is about the PC.
// The second is too when nothing is recording, and about the recorder
// when something is, so the caller decides what it means. `inFront` is
// the window the runner found in front of the source, if it lost its place.
// A tray command the recorder's window refused is the recorder's doing
// (it had exited, or stopped reading its messages), so it is listed in
// `undelivered` and not as a problem: the clip that never came is judged.
function sourceHealth(player, expectedFps, inFront = null) {
    const seconds = player.info.seconds.filter(second => second.t > 3);
    const problems = [];
    if (player.info.exit !== 0) problems.push(`the source exited with code ${player.info.exit}`);
    const hidden = seconds.filter(second => !second.uncovered).length;
    const background = seconds.filter(second => !second.foreground).length;
    if (hidden) problems.push(`another window covered the source for ${hidden} s`);
    const holder = inFront ? ` ("${inFront.title}" was, a ${inFront.class} window of process ${inFront.pid})` : '';
    if (background) problems.push(`the source was not the foreground window for ${background} s${holder}`);
    if (player.info.occludedPresents) problems.push(`${player.info.occludedPresents} presents were occluded`);
    const undelivered = [];
    for (const event of player.info.events) {
        if (!event.fired) problems.push(`the ${event.name} event never fired`);
        else if (event.command && !event.posted) undelivered.push(event.name);
    }
    const missedSeconds = expectedFps ? seconds.filter(second => Math.abs(second.fps - expectedFps) > expectedFps * 0.02).length : 0;
    return { problems, undelivered, missedSeconds, seconds: seconds.length };
}

module.exports = { smoothness, bitrate, sync, findClicks, clickTemplate, recordingBounds, replayBounds, cost, processCores, sourceRate, sourceHealth, readCsv, sampleHeader, CLICK_RATE, CLICK_SAMPLES };
