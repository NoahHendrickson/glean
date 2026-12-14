'use strict';
// Running ffmpeg and friends, and the small statistics every part shares.

const { spawn, execFileSync } = require('node:child_process');
const os = require('node:os');

// How many threads the heavy steps (decoding, VMAF, test encodes) may use.
// REVERIE_BENCH_THREADS lowers it, for a PC that is busy with something else.
function threads() {
    const wanted = Number(process.env.REVERIE_BENCH_THREADS);
    return Number.isInteger(wanted) && wanted > 0 ? wanted : os.cpus().length;
}

// Runs a program to completion. Children run below normal priority: on an
// idle PC they still get every core, and on a busy one they give way.
// `input` is a Buffer, or a function that writes to the child's stdin and
// returns a promise. Resolves with stdout as a Buffer.
function run(program, args, { input, cwd, allowFailure = false, env } = {}) {
    return new Promise((resolve, reject) => {
        const child = spawn(program, args, { cwd, env, windowsHide: true, stdio: [input ? 'pipe' : 'ignore', 'pipe', 'pipe'] });
        try {
            os.setPriority(child.pid, os.constants.priority.PRIORITY_BELOW_NORMAL);
        } catch { /* it already exited */ }
        const out = [];
        const err = [];
        child.stdout.on('data', chunk => out.push(chunk));
        child.stderr.on('data', chunk => err.push(chunk));
        child.on('error', reject);
        // A child that exits early breaks the pipe under the writer. That
        // failure is kept, not thrown: the child's own exit code and words
        // say why, and they are only known once it has closed.
        let feeding = Promise.resolve();
        let feedError = null;
        if (input) {
            child.stdin.on('error', () => { /* the child's exit code says why */ });
            if (typeof input === 'function') {
                feeding = Promise.resolve().then(() => input(child.stdin)).then(() => child.stdin.end(), error => {
                    feedError = error;
                    child.stdin.destroy();
                });
            } else {
                child.stdin.end(input);
            }
        }
        child.on('close', code => {
            const stderr = Buffer.concat(err).toString();
            feeding.then(() => {
                if (code !== 0 && !allowFailure) {
                    reject(new Error(`${program} exited with ${code}: ${stderr.trim().slice(-2000)}`));
                } else if (feedError && !allowFailure) {
                    reject(feedError);
                } else {
                    resolve({ stdout: Buffer.concat(out), stderr, code });
                }
            });
        });
    });
}

// Writes to a stream and waits until the chunk is handed on, so a slow
// reader holds the writer back.
function write(stream, chunk) {
    return new Promise((resolve, reject) => stream.write(chunk, error => (error ? reject(error) : resolve())));
}

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

// Waits until `test` holds, or throws after `seconds`.
async function waitFor(test, seconds, what) {
    const deadline = Date.now() + seconds * 1000;
    for (;;) {
        if (await test()) return;
        if (Date.now() > deadline) throw new Error(`Timed out waiting for ${what}`);
        await sleep(250);
    }
}

// Is the process still there?
function alive(pid) {
    try {
        process.kill(pid, 0);
        return true;
    } catch (error) {
        return error.code === 'EPERM';
    }
}

function toolVersion(program) {
    try {
        return execFileSync(program, ['-version'], { windowsHide: true, encoding: 'utf8' }).split(/\r?\n/)[0].trim();
    } catch {
        return null;
    }
}

const sum = values => values.reduce((total, value) => total + value, 0);
const mean = values => (values.length ? sum(values) / values.length : null);

function sd(values) {
    if (values.length < 2) return 0;
    const m = mean(values);
    return Math.sqrt(sum(values.map(value => (value - m) ** 2)) / (values.length - 1));
}

function median(values) {
    if (!values.length) return null;
    const sorted = [...values].sort((a, b) => a - b);
    const middle = sorted.length >> 1;
    return sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
}

// Nearest-rank percentile, 0..100.
function percentile(values, p) {
    if (!values.length) return null;
    const sorted = [...values].sort((a, b) => a - b);
    return sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1))];
}

// Least-squares slope of y over x.
function slope(xs, ys) {
    if (xs.length < 2) return 0;
    const mx = mean(xs);
    const my = mean(ys);
    const spread = sum(xs.map(x => (x - mx) ** 2));
    return spread === 0 ? 0 : sum(xs.map((x, i) => (x - mx) * (ys[i] - my))) / spread;
}

const round = (value, digits = 3) => (value === null || value === undefined || Number.isNaN(value) ? null : Number(value.toFixed(digits)));

module.exports = { run, write, sleep, waitFor, alive, threads, toolVersion, sum, mean, sd, median, percentile, slope, round };
