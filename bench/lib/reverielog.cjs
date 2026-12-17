'use strict';
// Reverie's log, read in one place. The log's wording is the only interface
// the benchmark has to what Reverie did, so every pattern lives here.

const fs = require('node:fs');

const HEALTH = /health: video (\d+) ticks \((\d+) new frames, (\d+) repeats, (\d+) late, (\d+) skips\), (\d+) encoder starts, (\d+) pipeline restarts; audio (\d+) late buffers, (\d+) drift fixes, (\d+) captures lost/;
// "starting encoder ..., 150 Mbps, AV1" up to 0.4.3. Builds with
// rate-control modes write it once the encoder is up:
// "started encoder ..., 300 Mbps ceiling, quality 28 rate control, AV1".
// When the encoder refused the mode in the settings and runs another,
// the line says so: "flat rate control (asked for quality 20), AV1".
// The self-test holds this pattern to every wording Reverie has used.
const ENCODER = /start(?:ing|ed) encoder (\d+)x(\d+) @ (\d+) fps, (\d+) Mbps(?: ceiling)?(?:, (.+?) rate control(?: \(asked for ([^)]*)\))?)?, ([^,]+)$/;
// Builds before 0.5.0 were called glean.
const STARTING = /(?:Reverie|glean) (\S+) starting/;
const REPLAY_SAVED = /INFO\s+saved (.+\.mp4)\s*$/;
const RECORDING_SAVED = /recording saved (.+\.mp4)\s*$|recording stopped: .*; saved (.+\.mp4)\s*$/;
const RECORDING_BEGAN = /recording started/;
const RECORDING_ENDED = /recording (saved|stopped|failed|ended)|recording: saved/;
// Reverie's account of a saved replay's ticks, since 0.5.0: "held frames in
// the saved clip (20.8 s): ...; 2400 frames thrown away (a newer one was in
// the pool); ...; busy ticks, frames thrown away, waits and ages are counted
// over the 21 whole seconds it touches". Only the newest such line counts,
// and not when it says its counts are incomplete or there was no busy picture.
const HELD_LINE = /held frames in the saved clip \(/;
const HELD = /held frames in the saved clip \(([\d.]+) s\): .*?; (\d+) frames thrown away \(.*?counted over the (\d+) whole seconds/;
// A hotkey another program holds says nothing about recording, and depends
// on what else is running.
const HOTKEY_NOISE = / WARN\s+(hotkey |tray: showing a problem: .*already used)/;

// The line without its date, time and level.
const message = line => line.replace(/^\S+ \S+ \S+\s+/, '');

// What a log says. Everything is about the whole text, except
// `recordingNow`, which is about the last time Reverie started.
function parse(text) {
    const lines = text.split(/\r?\n/);
    const find = pattern => {
        for (const line of lines) {
            const match = pattern.exec(line);
            if (match) return match;
        }
        return null;
    };
    const last = pattern => {
        for (let i = lines.length - 1; i >= 0; i--) {
            const match = pattern.exec(lines[i]);
            if (match) return match;
        }
        return null;
    };
    // Reverie writes its counters once a minute, and not when it exits: a
    // log from a shorter run has none, which is not the same as zeros.
    let health = null;
    for (const line of lines) {
        const match = HEALTH.exec(line);
        if (!match) continue;
        health = health || { ticks: 0, newFrames: 0, repeats: 0, lateTicks: 0, skips: 0, encoderStarts: 0, pipelineRestarts: 0, audioLate: 0, audioDrift: 0, audioLost: 0 };
        Object.keys(health).forEach((key, i) => { health[key] += Number(match[i + 1]); });
    }
    const version = find(STARTING);
    const encoder = find(ENCODER);
    const tuning = find(/(NVENC \w+: .+)$/);
    const rejected = last(/settings: .*doesn't load.*$/);
    const failed = last(/couldn't run.*$|already running.*$|not starting: .*$/);
    const replay = last(REPLAY_SAVED);
    const recording = last(RECORDING_SAVED);
    const heldLine = last(HELD_LINE);
    const held = heldLine && !/INCOMPLETE/.test(heldLine.input) ? HELD.exec(heldLine.input) : null;
    const lockWaits = lines.map(line => /drain avg ([\d.]+) ms, max ([\d.]+) ms/.exec(line)).filter(Boolean);
    const session = lines.slice(Math.max(lines.map(line => STARTING.test(line)).lastIndexOf(true), 0));
    return {
        version: version ? version[1] : null,
        // The encoder is running: Reverie is recording into its replay buffer.
        started: Boolean(encoder),
        encoder: encoder ? {
            width: Number(encoder[1]), height: Number(encoder[2]), fps: Number(encoder[3]), mbps: Number(encoder[4]),
            rateControl: encoder[5] || null, asked: encoder[6] || null, codec: encoder[7].trim(),
        } : null,
        tuning: tuning ? tuning[1] : null,
        // Reverie could not read its settings file (and went on with its
        // defaults): its own complaint, or null.
        rejected: rejected ? message(rejected[0]) : null,
        // Reverie gave up starting: its own words, or null.
        failed: failed ? message(failed[0]) : null,
        capture: lines.filter(line => / capture: /.test(line)).map(line => line.replace(/^.*? capture: /, '')),
        // The counters summed over the log's health lines, or null with none.
        health,
        // Frames thrown away in the newest saved replay, and the whole
        // seconds they were counted over; null when it says nothing of them.
        held: held ? { clipSeconds: Number(held[1]), thrown: Number(held[2]), seconds: Number(held[3]) } : null,
        drainMaxMs: lockWaits.length ? Math.max(...lockWaits.map(match => Number(match[2]))) : null,
        errors: lines.filter(line => /^\S+ \S+ ERROR /.test(line)),
        warnings: lines.filter(line => /^\S+ \S+ WARN /.test(line) && !HOTKEY_NOISE.test(line)),
        // Every file saved, then the newest replay and the newest recording.
        saved: lines.map(line => / saved (.+\.mp4)\s*$/.exec(line)).filter(Boolean).map(match => match[1].trim()),
        replay: replay ? replay[1].trim() : null,
        recording: recording ? (recording[1] || recording[2]).trim() : null,
        recordingNow: session.map(line => RECORDING_BEGAN.test(line)).lastIndexOf(true) >
            session.map(line => RECORDING_ENDED.test(line)).lastIndexOf(true),
        tail: lines.filter(Boolean).slice(-6).join('\n'),
    };
}

// Parses a log file, or its last `tailBytes` when given. A missing file
// reads as an empty log.
function read(file, tailBytes = null) {
    if (!fs.existsSync(file)) return parse('');
    if (tailBytes === null) return parse(fs.readFileSync(file, 'utf8'));
    const size = fs.statSync(file).size;
    const tail = Buffer.alloc(Math.min(size, tailBytes));
    const handle = fs.openSync(file, 'r');
    fs.readSync(handle, tail, 0, tail.length, size - tail.length);
    fs.closeSync(handle);
    return parse(tail.toString('utf8'));
}

module.exports = { parse, read };
