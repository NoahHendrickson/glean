'use strict';
// The live part: shows the scene full screen, runs a recorder against it
// and collects what analyze.cjs scores. Needs the real GPU and display.
//
// One pass over a suite, per scenario:
//   1. recording off: the source alone, for the cost baseline;
//   2. the recorder: the same source while it records.
// The recorder under test runs with its own settings and files (see
// `startGlean`), so the owner's settings, log and clips are untouched.
// A glean that was already running is closed for the pass and started
// again afterwards.

const { execFileSync, spawn } = require('node:child_process');
const { createHash } = require('node:crypto');
const { createInterface } = require('node:readline');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const scene = require('./scene.cjs');
const source = require('./source.cjs');
const nvidia = require('./nvidia.cjs');
const clip = require('./clip.cjs');
const measure = require('./measure.cjs');
const analyze = require('./analyze.cjs');
const { describeProfile } = require('./compare.cjs');
const { toolVersion, round } = require('./tools.cjs');

const BENCH = path.resolve(__dirname, '..');

// GPU work per frame, in iterations of the load shader per pixel. It keeps
// the card clocked up, like a game with headroom, so that what recording
// adds is measured at a realistic clock and not on an idle card. On the
// RTX 5090 this is about 36% GPU and 246 W at 240 fps.
// Changing it changes every cost number: results only compare with
// baselines taken at the same load.
const LOADS = { steady: 2500 };

// The benchmark is deliberately light on the GPU. On 2026-12-12 a load of
// 10000 took this PC's RTX 5090 offline two seconds after it passed
// 500 W, and the PC had to be restarted. The load used here has run
// cleanly. So no run may ask for more than `MAX_LOAD`, and every run is
// stopped the moment the card draws `POWER_LIMIT_W`.
const MAX_LOAD = 2500;
const POWER_LIMIT_W = 320;

// What the source does in each scenario.
//   sync          refreshes per present
//   step          scene frames per present
//   expectFps     the rate a healthy source holds
//   expectedStep  presents one recorded frame should advance
const SCENARIOS = {
    pace240: {
        name: 'pace240', title: '240 Hz source locked to the display', sync: 1, step: 1, timebase: 'present',
        load: LOADS.steady, expectFps: 240, expectedStep: 2, record: true, save: true,
    },
    pace120: {
        name: 'pace120', title: '120 fps source on the 240 Hz display', sync: 2, step: 2, timebase: 'present',
        load: LOADS.steady, expectFps: 120, expectedStep: 1, record: false, save: true,
    },
};
// `standard` is one scenario and about 90 seconds on screen. `full` adds
// the second scenario and about a minute.
const SUITES = { standard: ['pace240'], full: ['pace240', 'pace120'] };

// The recorder settings every run uses, whatever the owner's are.
const PROFILE = { codec: 'av1', fps: 120, bitrateMbps: 150, replaySeconds: 20 };

// The same, with settings from the command line on top: a map of
// glean.toml keys, `<table>.<key>`, to values. Keys the profile already
// names change it; any other is written to the recorder's settings as it
// is and listed under `set`, so results taken on different settings are
// never compared as if they were the same.
const PROFILE_KEYS = { 'video.codec': 'codec', 'video.fps': 'fps', 'video.bitrate_mbps': 'bitrateMbps', 'replay.seconds': 'replaySeconds' };
const OWN_KEYS = ['video.monitor', 'output.folder'];

function profileWith(overrides = {}) {
    const profile = { ...PROFILE };
    const set = {};
    for (const key of Object.keys(overrides).sort()) {
        const value = overrides[key];
        if (!/^[a-z_]+\.[a-z_]+$/.test(key)) throw new Refusal(`A setting is written <table>.<key>=<value>, such as video.rate_control=quality; got "${key}"`);
        if (OWN_KEYS.includes(key)) throw new Refusal(`${key} is set by the benchmark itself`);
        if (!PROFILE_KEYS[key]) set[key] = value;
        else if (typeof value !== typeof PROFILE[PROFILE_KEYS[key]]) throw new Refusal(`${key} takes a ${typeof PROFILE[PROFILE_KEYS[key]]}, got "${value}"`);
        else profile[PROFILE_KEYS[key]] = value;
    }
    if (Object.keys(set).length) profile.set = set;
    return profile;
}



// A run is kept short. The cost window and the saved replay cover the same
// seconds: the replay is saved just after the window closes.
const WARMUP = 6; // seconds of source before anything is measured
const COST = 20; // seconds of resource sampling
const RECORDING = 12; // seconds of the start/stop recording

class Refusal extends Error { }

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

async function waitFor(test, seconds, what) {
    const deadline = Date.now() + seconds * 1000;
    for (;;) {
        if (await test()) return;
        if (Date.now() > deadline) throw new Error(`Timed out waiting for ${what}`);
        await sleep(250);
    }
}

function alive(pid) {
    try {
        process.kill(pid, 0);
        return true;
    } catch (error) {
        return error.code === 'EPERM';
    }
}

const sha256 = file => createHash('sha256').update(fs.readFileSync(file)).digest('hex');

// When each event fires, in seconds after the source starts.
function timeline(scenario, mode, profile) {
    const marks = [{ at: WARMUP, name: 'cost-begin' }, { at: WARMUP + COST, name: 'cost-end' }];
    let t = WARMUP + COST + 1;
    if (mode === 'off') return { marks, seconds: t + 1 };
    if (scenario.save) {
        // The recorder started before the source did, so by now its whole
        // replay is footage of this run.
        if (profile.replaySeconds > t - 1) throw new Error('The replay is longer than the run before it is saved');
        marks.push({ at: t, name: 'save', command: mode === 'glean' ? 'save' : null });
        t += 3;
    }
    if (scenario.record && mode === 'glean') {
        marks.push({ at: t, name: 'record-start', command: 'record' }, { at: t + RECORDING, name: 'record-stop', command: 'record' });
        t += RECORDING + 3;
    }
    return { marks, seconds: t + 1 };
}

// ---- preparation -------------------------------------------------------------

function requireTools() {
    for (const tool of ['ffmpeg', 'ffprobe']) {
        if (!toolVersion(tool)) throw new Refusal(`${tool} is not on PATH`);
    }
    const filters = execFileSync('ffmpeg', ['-hide_banner', '-filters'], { encoding: 'utf8', windowsHide: true });
    if (!/\blibvmaf\b/.test(filters)) throw new Refusal('This ffmpeg was built without libvmaf');
}

function playerInfo(player) {
    return JSON.parse(execFileSync(player, ['info'], { encoding: 'utf8', windowsHide: true }));
}

function prepare(options) {
    requireTools();
    const cacheDir = path.join(BENCH, '.cache');
    const loaded = scene.load(cacheDir);
    const player = source.build(cacheDir);
    const info = playerInfo(player);
    const gpu = nvidia.card(options.gpu);
    return {
        cacheDir, player, sceneFile: loaded.file, sceneData: loaded.scene, gpuIndex: options.gpu,
        env: {
            machine: os.hostname(), os: `${os.type()} ${os.release()}`, cpu: os.cpus()[0].model.trim(), ramGiB: round(os.totalmem() / 2 ** 30, 1),
            gpu: gpu.name, driver: gpu.driver, display: info.display, ffmpeg: toolVersion('ffmpeg'), node: process.version,
        },
        tool: { sceneSha256: loaded.sha256, sourceSha256: source.sha256(), loads: LOADS, timing: { WARMUP, COST, RECORDING } },
    };
}

// The benchmark takes over the primary display and restarts the recorder,
// so it stops rather than do that under someone using the PC.
function assertFree(ctx, options) {
    if (options.force) return;
    const info = playerInfo(ctx.player);
    const front = info.foreground;
    if (info.idleSeconds < 120) {
        throw new Refusal(`The PC was used ${Math.round(info.idleSeconds)} s ago (foreground: "${front.title}"). ` +
            'The benchmark takes over the main display for several minutes; run it when the PC is free, or pass --force.');
    }
    if (front.fullscreen && !/^(Progman|WorkerW|Shell_TrayWnd)$/.test(front.class)) {
        throw new Refusal(`A full-screen window is in front ("${front.title}"). Close it, or pass --force.`);
    }
    const busy = nvidia.utilization(ctx.gpuIndex);
    if (busy > 40) throw new Refusal(`The GPU is ${busy}% busy with something else. Close it, or pass --force.`);
}

// With the recorders closed, nothing else should be using the GPU: a game
// left running in the background would be measured as part of the cost.
async function assertQuiet(ctx, options) {
    if (options.force) return;
    let total = 0;
    for (let i = 0; i < 8; i++) {
        await sleep(500);
        total += nvidia.utilization(ctx.gpuIndex);
    }
    const busy = Math.round(total / 8);
    if (busy > 10) {
        throw new Refusal(`The GPU is ${busy}% busy with no recorder running, so something else is using it (a game in the background?). ` +
            'Close it for results that can be compared, or pass --force.');
    }
}

// ---- recorders already on the PC ------------------------------------------------

function runningGleans() {
    const out = execFileSync('powershell', ['-NoProfile', '-NonInteractive', '-Command',
        "Get-CimInstance Win32_Process -Filter \"Name='glean.exe'\" | ForEach-Object { \"$($_.ProcessId)|$($_.ExecutablePath)\" }"],
    { encoding: 'utf8', windowsHide: true });
    return out.split(/\r?\n/).filter(Boolean).map(line => {
        const [pid, exe] = line.split('|');
        return { pid: Number(pid), path: exe };
    });
}

// True when the owner's glean is in the middle of a recording.
function ownerRecording() {
    const log = path.join(process.env.LOCALAPPDATA || '', 'glean', 'glean.log');
    if (!fs.existsSync(log)) return false;
    const size = fs.statSync(log).size;
    const tail = Buffer.alloc(Math.min(size, 400000));
    const handle = fs.openSync(log, 'r');
    fs.readSync(handle, tail, 0, tail.length, size - tail.length);
    fs.closeSync(handle);
    const lines = tail.toString('utf8').split(/\r?\n/);
    const session = lines.map(line => /glean \S+ starting/.test(line)).lastIndexOf(true);
    const since = lines.slice(Math.max(session, 0));
    const started = since.map(line => /recording started/.test(line)).lastIndexOf(true);
    const ended = since.map(line => /recording (saved|stopped|failed|ended)|recording: saved/.test(line)).lastIndexOf(true);
    return started > ended;
}

function tray(ctx, pid, command) {
    execFileSync(ctx.player, ['tray', '--pid', String(pid), '--cmd', command], { windowsHide: true, stdio: 'ignore' });
}

async function closeGlean(ctx, pid) {
    try {
        tray(ctx, pid, 'exit');
        await waitFor(() => !alive(pid), 20, 'glean to exit');
    } catch (error) {
        if (!alive(pid)) return;
        throw new Error(`glean (process ${pid}) did not exit from its tray: ${error.message}`);
    }
}

// Frees the display and the encoder. Returns what to put back afterwards.
async function takeOver(ctx, options, log) {
    const undo = [];
    try {
        const gleans = runningGleans();
        if (gleans.length && ownerRecording()) throw new Refusal('glean is recording right now. Stop the recording first.');
        for (const glean of gleans) {
            log(`closing the running glean (process ${glean.pid}); its unsaved replay buffer is discarded`);
            await closeGlean(ctx, glean.pid);
            undo.push(async () => {
                spawn(glean.path, [], { detached: true, stdio: 'ignore', cwd: path.dirname(glean.path) }).unref();
                log(`started ${glean.path} again`);
            });
        }
        const idle = async () => {
            for (let i = 0; i < 20; i++) {
                if (nvidia.encoderSessions(ctx.gpuIndex) === 0) return true;
                await sleep(250);
            }
            return false;
        };
        if (!(await idle())) {
            let replay = false;
            try { replay = await nvidia.instantReplayEnabled(); } catch { /* no agent to ask */ }
            if (!replay) {
                const holders = await nvidia.encoderProcesses(ctx.gpuIndex);
                throw new Refusal(`Another program is using the video encoder${holders.length ? `: ${nvidia.describeProcesses(holders)}` : ''}. Close it and run again.`);
            }
            if (!options.pauseNvidia && options.recorder !== 'nvidia') {
                throw new Refusal('NVIDIA Instant Replay is on and would be measured along with the recorder. ' +
                    'Turn it off, or pass --pause-nvidia to switch it off for the run and back on afterwards (its unsaved replay is discarded).');
            }
            log('switching NVIDIA Instant Replay off for the run');
            await nvidia.setInstantReplay(false);
            undo.push(async () => {
                await nvidia.setInstantReplay(true);
                log('switched NVIDIA Instant Replay back on');
            });
            if (!(await idle())) throw new Refusal('An NVENC session stayed open after Instant Replay was switched off.');
        }
    } catch (error) {
        await restore(undo, log);
        throw error;
    }
    return undo;
}

async function restore(undo, log) {
    for (const step of undo.reverse()) {
        try {
            await step();
        } catch (error) {
            log(`COULD NOT RESTORE: ${error.message}`);
        }
    }
}

// ---- the recorder under test ------------------------------------------------------

// Settings that only keep the run clean: the PC's sound on a track of its
// own (the default first track also mixes in the microphone), and no
// "Clip saved" card or chime. A build that doesn't know one of these keys
// is run without them.
const OPTIONAL_SETTINGS = {
    audio: { clip_tracks: 'two', recording_tracks: 'two' },
    notice: { corner: 'off', sound: false },
    updates: { check_automatically: false },
};

// The glean.toml a run's recorder starts on.
function settings(profile, clips, optional) {
    const tables = {
        video: { codec: profile.codec, fps: profile.fps, bitrate_mbps: profile.bitrateMbps, monitor: 0 },
        replay: { seconds: profile.replaySeconds, storage: 'disk' },
        output: {},
    };
    if (optional) for (const [table, values] of Object.entries(OPTIONAL_SETTINGS)) tables[table] = { ...values };
    for (const [key, value] of Object.entries(profile.set || {})) {
        const [table, name] = key.split('.');
        tables[table] = { ...tables[table], [name]: value };
    }
    const lines = [];
    for (const [table, values] of Object.entries(tables)) {
        lines.push(`[${table}]`);
        for (const [name, value] of Object.entries(values)) lines.push(`${name} = ${typeof value === 'string' ? JSON.stringify(value) : value}`);
        // A literal string: the folder's backslashes are not escapes.
        if (table === 'output') lines.push(`folder = '${clips}'`);
        lines.push('');
    }
    return lines.join('\n');
}

// Starts the glean under test on settings and folders of its own. glean
// finds its files through %APPDATA% and %LOCALAPPDATA%, so pointing those
// at the run folder gives it a private settings file, log and replay
// buffer without any change to glean, and leaves the owner's alone.
async function startGlean(ctx, runDir, profile, log) {
    const sandbox = path.join(runDir, 'recorder');
    const roaming = path.join(sandbox, 'Roaming');
    const local = path.join(sandbox, 'Local');
    const clips = path.join(runDir, 'clips');
    const logFile = path.join(local, 'glean', 'glean.log');
    const readLog = () => (fs.existsSync(logFile) ? fs.readFileSync(logFile, 'utf8') : '');
    let rejection = '';
    for (const optional of [true, false]) {
        fs.rmSync(sandbox, { recursive: true, force: true });
        fs.mkdirSync(path.join(roaming, 'glean'), { recursive: true });
        fs.mkdirSync(path.join(local, 'glean'), { recursive: true });
        fs.mkdirSync(clips, { recursive: true });
        fs.writeFileSync(path.join(roaming, 'glean', 'glean.toml'), settings(profile, clips, optional));
        const child = spawn(ctx.target.path, [], {
            detached: true, stdio: 'ignore', cwd: path.dirname(ctx.target.path),
            env: { ...process.env, APPDATA: roaming, LOCALAPPDATA: local },
        });
        child.unref();
        const pid = child.pid;
        try {
            await waitFor(() => /starting encoder|doesn't load|couldn't run|already running/.test(readLog()) || !alive(pid), 40, 'the recorder to start');
        } catch (error) {
            if (alive(pid)) process.kill(pid);
            throw error;
        }
        const text = readLog();
        if (/doesn't load/.test(text)) {
            // This build doesn't know one of the optional keys: try without them.
            rejection = text.split(/\r?\n/).filter(line => /doesn't load/.test(line)).pop().replace(/^\S+ \S+ \S+\s+/, '');
            await closeGlean(ctx, pid);
            continue;
        }
        if (!alive(pid) || !/starting encoder/.test(text)) throw new Error(`The recorder did not start:\n${text.trim().split(/\r?\n/).slice(-6).join('\n')}`);
        await waitFor(() => nvidia.encoderSessions(ctx.gpuIndex) === 1, 15, 'one NVENC session');
        const started = analyze.gleanLog(text);
        const e = started.encoder;
        if (e && (e.fps !== profile.fps || e.mbps !== profile.bitrateMbps || e.codec.toLowerCase() !== profile.codec)) {
            await closeGlean(ctx, pid);
            throw new Error(`The recorder started ${e.codec} ${e.fps} fps ${e.mbps} Mbps, not the ${describeProfile(profile)} it was asked for`);
        }
        if (!e) log("could not read the encoder's settings from the recorder's log; they are not checked");
        log(`recorder: glean ${started.version}${e && e.rateControl ? `, ${e.rateControl} rate control` : ''}, ${started.tuning || (e ? e.codec : '')}`);
        return { name: 'glean', pid, logFile, version: started.version, readLog };
    }
    // glean falls back to its defaults when it can't read its settings, so
    // going on would measure the wrong thing.
    throw new Refusal(`This glean does not accept the settings for the run (${describeProfile(profile)}): ${rejection}`);
}

function newestClip(folder, since) {
    let best = null;
    const walk = (dir, depth) => {
        for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
            const full = path.join(dir, entry.name);
            if (entry.isDirectory() && depth < 3) walk(full, depth + 1);
            else if (entry.isFile() && /\.mp4$/i.test(entry.name)) {
                const stat = fs.statSync(full);
                if (stat.mtimeMs >= since && (!best || stat.mtimeMs > best.mtimeMs)) best = { file: full, mtimeMs: stat.mtimeMs };
            }
        }
    };
    walk(folder, 0);
    return best ? best.file : null;
}

// ---- one run ------------------------------------------------------------------------

async function runOnce(ctx, scenario, mode, runDir, options, log) {
    if (!(scenario.load <= MAX_LOAD)) throw new Refusal(`A GPU load of ${scenario.load} is over the limit of ${MAX_LOAD} (see MAX_LOAD in bench/lib/run.cjs)`);
    fs.mkdirSync(runDir, { recursive: true });
    const profile = ctx.profile;
    let recorder = null;
    if (mode === 'glean') recorder = await startGlean(ctx, runDir, profile, log);
    if (mode === 'nvidia') {
        await nvidia.setInstantReplay(true);
        await waitFor(() => nvidia.encoderSessions(ctx.gpuIndex) === 1, 20, 'Instant Replay to start encoding');
        recorder = { name: 'nvidia' };
    }
    const clips = {};
    let gpu = null;
    let sampler = null;
    try {
        await sleep(mode === 'off' ? 1000 : 5000);
        const { marks, seconds } = timeline(scenario, mode, profile);
        const args = ['play', '--scene', ctx.sceneFile, '--out', runDir, '--seconds', String(seconds), '--sync', String(scenario.sync),
            '--step', String(scenario.step), '--timebase', scenario.timebase, '--load', String(scenario.load), '--expect-hz', String(options.hz)];
        if (mode === 'glean') args.push('--tray-pid', String(recorder.pid));
        for (const mark of marks) args.push('--at', `${mark.at}:${mark.name}${mark.command ? `:${mark.command}` : ''}`);
        const sampleArgs = ['sample', '--out', path.join(runDir, 'samples.csv'), '--interval-ms', '500', '--seconds', String(seconds + 120)];
        if (recorder && recorder.pid) sampleArgs.push('--pid', `${recorder.name}=${recorder.pid}`);
        // The card's counters arrive twice a second. A reading at the power
        // limit ends the run at once.
        // A second encoder session means another program is encoding video:
        // it shares the encoder with the recorder and its work lands in
        // every number, so the run ends as soon as that program is found.
        let player = null;
        let overPower = null;
        let intruders = null;
        let extra = 0;
        let looking = false;
        const expected = mode === 'off' ? 0 : 1;
        gpu = nvidia.sample(path.join(runDir, 'nvidia.csv'), ctx.gpuIndex, row => {
            if (row.powerW >= POWER_LIMIT_W && overPower === null) {
                overPower = row.powerW;
                if (player) player.kill();
            }
            extra = row.sessions > expected ? extra + 1 : 0;
            if (extra >= 2 && !looking && !intruders && mode !== 'nvidia') {
                looking = true;
                nvidia.encoderProcesses(ctx.gpuIndex).then(holders => {
                    const others = holders.filter(holder => !recorder || holder.pid !== recorder.pid);
                    if (others.length) {
                        intruders = others;
                        if (player) player.kill();
                    }
                    looking = false;
                    extra = 0;
                });
            }
        });
        sampler = spawn(ctx.player, sampleArgs, { windowsHide: true, stdio: 'ignore' });

        const save = marks.find(mark => mark.name === 'save');
        let savedAt = null;
        let saving = Promise.resolve();
        player = spawn(ctx.player, args, { stdio: ['ignore', 'pipe', 'pipe'] });
        let errors = '';
        player.stderr.on('data', chunk => { errors += chunk; });
        createInterface({ input: player.stdout }).on('line', line => {
            const t = Number(line.split(',')[0]);
            if (mode === 'nvidia' && save && savedAt === null && t >= save.at) {
                savedAt = Date.now();
                saving = nvidia.saveInstantReplay();
            }
        });
        const code = await new Promise(resolve => player.on('close', resolve));
        if (overPower !== null) {
            throw new Refusal(`Stopped: the GPU drew ${overPower} W, at or over the benchmark's limit of ${POWER_LIMIT_W} W. Nothing else should be using the GPU during a run.`);
        }
        if (intruders) {
            throw new Refusal(`Stopped: another program started using the video encoder during the run: ${nvidia.describeProcesses(intruders)}. ` +
                'It shares the encoder with the recorder, so the numbers would not be the recorder\'s own. Run again when it has finished.');
        }
        if (code === 2) throw new Refusal('The source was closed from the keyboard, so the benchmark stopped.');
        if (code !== 0) throw new Error(`The source failed: ${errors.trim()}`);
        await saving;

        if (mode === 'glean') {
            const wanted = (scenario.record ? 1 : 0) + (scenario.save ? 1 : 0);
            const saved = () => analyze.gleanLog(recorder.readLog()).saved;
            try {
                await waitFor(() => saved().length >= wanted, 90, 'the recorder to finish saving');
            } catch { /* analysis reports the missing clip */ }
            const text = recorder.readLog();
            const recording = /recording saved (.+\.mp4)\s*$/m.exec(text) || /recording stopped: .*; saved (.+\.mp4)\s*$/m.exec(text);
            const replay = /INFO\s+saved (.+\.mp4)\s*$/m.exec(text);
            if (recording) clips.recording = recording[1].trim();
            if (replay) clips.replay = replay[1].trim();
        }
        if (mode === 'nvidia' && savedAt !== null) {
            const folder = options.nvidiaFolder || path.join(os.homedir(), 'Videos');
            let found = null;
            await waitFor(() => (found = newestClip(folder, savedAt - 2000)) !== null, 60, 'Instant Replay to write its clip').catch(() => { });
            if (found) {
                // Wait for the writer to let go, then bring the clip into the run.
                await sleep(3000);
                const local = path.join(runDir, 'clips', 'nvidia-replay.mp4');
                fs.mkdirSync(path.dirname(local), { recursive: true });
                try {
                    fs.renameSync(found, local);
                } catch {
                    fs.copyFileSync(found, local);
                    fs.rmSync(found, { force: true });
                }
                clips.replay = local;
            }
        }
    } finally {
        if (gpu) await gpu.stop();
        if (sampler) sampler.kill();
        if (mode === 'glean') {
            await closeGlean(ctx, recorder.pid);
            if (fs.existsSync(recorder.logFile)) fs.copyFileSync(recorder.logFile, path.join(runDir, 'glean.log'));
        }
        if (mode === 'nvidia') await nvidia.setInstantReplay(false);
    }
    fs.writeFileSync(path.join(runDir, 'run.json'), JSON.stringify({
        mode, scenario, profile, clips, recorder: recorder ? { name: recorder.name, version: recorder.version || null } : null,
    }, null, 2));
    return runDir;
}

// A run whose source lost the foreground or its frame rate is not repeated:
// the pass is reported as not usable, and the screen is not held longer.
async function run(ctx, scenario, mode, passDir, options, log) {
    const dir = path.join(passDir, `${scenario.name}-${mode}`);
    log(`${scenario.name}, ${mode === 'off' ? 'recording off' : mode}`);
    await runOnce(ctx, scenario, mode, dir, options, log);
    const problems = measure.sourceHealth(clip.readPlayer(dir), scenario.expectFps);
    if (problems.length) log(`  not usable: ${problems.join('; ')}`);
    return dir;
}

// ---- passes over the suite ----------------------------------------------------------

// Runs `body` with the display and the encoder taken over, and hands the
// PC back afterwards whatever happens.
async function session(ctx, options, log, body) {
    const undo = await takeOver(ctx, options, log);
    const interrupted = () => { restore(undo, log).finally(() => process.exit(130)); };
    process.once('SIGINT', interrupted);
    try {
        await assertQuiet(ctx, options);
        return await body();
    } finally {
        process.removeListener('SIGINT', interrupted);
        await restore(undo, log);
    }
}

// The live half of a pass: every scenario with recording off, then with
// the recorder. Leaves run folders and `pass.json` in `passDir`.
// A replay-only pass is the short one for comparing settings: no
// recording-off run and no start/stop recording, so no cost over off.
async function capture(ctx, passDir, options, log) {
    const started = Date.now();
    fs.mkdirSync(passDir, { recursive: true });
    const runs = {};
    for (const name of SUITES[options.suite]) {
        const scenario = options.replayOnly ? { ...SCENARIOS[name], record: false } : SCENARIOS[name];
        runs[name] = {};
        if (!options.replayOnly) runs[name].off = path.basename(await run(ctx, scenario, 'off', passDir, options, log));
        if (options.recorder !== 'off') runs[name].recorded = path.basename(await run(ctx, scenario, options.recorder, passDir, options, log));
    }
    fs.writeFileSync(path.join(passDir, 'pass.json'), JSON.stringify({
        schema: 1, label: options.label, startedAt: new Date(started).toISOString(), minutes: round((Date.now() - started) / 60000, 1),
        suite: options.suite, replayOnly: Boolean(options.replayOnly), env: ctx.env, tool: ctx.tool, profile: ctx.profile, target: ctx.target, runs,
    }, null, 2) + '\n');
}

// The other half: turns a captured pass into `result.json`. It needs
// neither the display nor the recorder, so it runs after the PC has been
// handed back, and can be run again later on a pass whose clips were kept.
async function score(passDir, sceneData, options, log) {
    const captured = JSON.parse(fs.readFileSync(path.join(passDir, 'pass.json'), 'utf8'));
    const metrics = {};
    const scenarios = {};
    const notes = [];
    let version = null;
    for (const [name, dirs] of Object.entries(captured.runs)) {
        log(`scoring ${name}`);
        const off = dirs.off ? await analyze.analyzeRun(path.join(passDir, dirs.off), sceneData) : null;
        const recorded = dirs.recorded ? await analyze.analyzeRun(path.join(passDir, dirs.recorded), sceneData) : null;
        Object.assign(metrics, analyze.combine(name, off, recorded));
        scenarios[name] = { title: SCENARIOS[name] ? SCENARIOS[name].title : name, off: off ? off.details : null, recorded: recorded ? recorded.details : null };
        for (const part of [off, recorded]) {
            for (const problem of part ? part.problems : []) notes.push(`${name}: ${problem}`);
        }
        if (recorded && recorded.details.log && recorded.details.log.version) version = recorded.details.log.version;
    }
    const { runs, ...header } = captured;
    const result = {
        ...header, target: { ...captured.target, version: version || captured.target.version || null },
        valid: notes.length === 0, notes, metrics, scenarios,
    };
    fs.writeFileSync(path.join(passDir, 'result.json'), JSON.stringify(result, null, 2) + '\n');
    // Clips are large (about 2 GB a pass). A pass that can't be trusted
    // keeps them, to show what went wrong.
    if (!options.keepClips && result.valid) {
        for (const entry of fs.readdirSync(passDir, { withFileTypes: true })) {
            if (!entry.isDirectory()) continue;
            for (const sub of ['clips', 'recorder', 'quality']) fs.rmSync(path.join(passDir, entry.name, sub), { recursive: true, force: true });
        }
    }
    return result;
}

// Resolves which recorder a pass measures.
function target(ctx, options) {
    if (options.recorder === 'off') return { kind: 'off', path: null };
    if (options.recorder === 'nvidia') {
        if (!fs.existsSync(nvidia.AGENT)) throw new Refusal(`The NVIDIA app's agent is not installed (${nvidia.AGENT})`);
        return { kind: 'nvidia', path: nvidia.AGENT, version: 'Instant Replay' };
    }
    let exe = options.glean;
    if (!exe) {
        const running = runningGleans();
        if (!running.length) throw new Refusal('No glean is running. Pass --glean <path to glean.exe>.');
        exe = running[0].path;
    }
    exe = path.resolve(exe);
    if (!fs.existsSync(exe)) throw new Refusal(`${exe} does not exist`);
    return { kind: 'glean', path: exe, sha256: sha256(exe), sizeBytes: fs.statSync(exe).size };
}

module.exports = { prepare, assertFree, target, session, capture, score, runOnce, timeline, playerInfo, profileWith, settings, Refusal, SCENARIOS, SUITES, PROFILE, LOADS, BENCH };
