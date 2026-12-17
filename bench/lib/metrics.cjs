'use strict';
// Every metric the benchmark reports: what it means, which way is better,
// the smallest change worth flagging, and any hard limit.
//
//   better  'higher' | 'lower' | 'same' (any move away from the baseline
//           is a change) | null (reported, never judged)
//   floor   the least change that counts, in the metric's unit. The
//           tolerance used is the larger of this and the measured noise
//           (see compare.cjs), so a noisy metric is never flagged for
//           noise and a quiet one is never flagged for a trivial change.
//   gate    a limit that holds whatever the baseline says.
//
// A result's metric keys are `<scenario>.<name>`, e.g. `pace240.quality.vmaf`.

const METRICS = {
    // Picture quality of the saved replay, against the exact reference.
    'quality.vmaf': { unit: '', better: 'higher', floor: 0.5, label: 'VMAF, mean' },
    'quality.vmafP05': { unit: '', better: 'higher', floor: 1.0, label: 'VMAF, worst 5% of frames' },
    'quality.vmafMin': { unit: '', better: null, label: 'VMAF, worst frame' },
    'quality.psnrY': { unit: 'dB', better: 'higher', floor: 0.25, label: 'PSNR (luma)' },
    'quality.ssim': { unit: '', better: 'higher', floor: 0.002, label: 'SSIM' },
    'quality.detailPsnrY': { unit: 'dB', better: 'higher', floor: 0.3, label: 'Fine detail: PSNR' },
    'quality.detailSsim': { unit: '', better: 'higher', floor: 0.003, label: 'Fine detail: SSIM' },
    'quality.darkPsnrY': { unit: 'dB', better: 'higher', floor: 0.3, label: 'Dark area: PSNR' },
    'quality.darkSsim': { unit: '', better: 'higher', floor: 0.003, label: 'Dark area: SSIM' },
    'quality.grainPsnrY': { unit: 'dB', better: 'higher', floor: 0.3, label: 'Grain: PSNR' },
    'quality.grainSsim': { unit: '', better: 'higher', floor: 0.005, label: 'Grain: SSIM' },
    'quality.hudPsnrY': { unit: 'dB', better: 'higher', floor: 0.3, label: 'Static text: PSNR' },
    'quality.hudSsim': { unit: '', better: 'higher', floor: 0.002, label: 'Static text: SSIM' },
    // Bit rates are judged as "changed", not better or worse: more bits
    // for a better picture is a choice, and the quality rows say whether
    // it paid.
    'quality.bitrateMbps': { unit: 'Mbps', better: 'same', floor: 4, label: 'Video bit rate' },
    'quality.peakSecondMbps': { unit: 'Mbps', better: 'same', floor: 8, label: 'Video bit rate, busiest second' },
    'quality.guessedFrames': { unit: 'frames', better: null, label: 'Frames scored without a readable marker' },

    // The scene's two stretches on their own: eight seconds where little
    // moves, then eight where everything does.
    'easy.vmaf': { unit: '', better: 'higher', floor: 0.5, label: 'Easy stretch: VMAF, mean' },
    'easy.vmafP05': { unit: '', better: 'higher', floor: 1.0, label: 'Easy stretch: VMAF, worst 5% of frames' },
    'easy.psnrY': { unit: 'dB', better: 'higher', floor: 0.3, label: 'Easy stretch: PSNR (luma)' },
    'easy.ssim': { unit: '', better: 'higher', floor: 0.002, label: 'Easy stretch: SSIM' },
    'easy.detailPsnrY': { unit: 'dB', better: 'higher', floor: 0.4, label: 'Easy stretch: fine detail PSNR' },
    'easy.darkPsnrY': { unit: 'dB', better: 'higher', floor: 0.4, label: 'Easy stretch: dark area PSNR' },
    'easy.bitrateMbps': { unit: 'Mbps', better: 'same', floor: 6, label: 'Easy stretch: video bit rate' },
    'hard.vmaf': { unit: '', better: 'higher', floor: 0.5, label: 'Hard stretch: VMAF, mean' },
    'hard.vmafP05': { unit: '', better: 'higher', floor: 1.0, label: 'Hard stretch: VMAF, worst 5% of frames' },
    'hard.psnrY': { unit: 'dB', better: 'higher', floor: 0.3, label: 'Hard stretch: PSNR (luma)' },
    'hard.ssim': { unit: '', better: 'higher', floor: 0.002, label: 'Hard stretch: SSIM' },
    'hard.detailPsnrY': { unit: 'dB', better: 'higher', floor: 0.4, label: 'Hard stretch: fine detail PSNR' },
    'hard.darkPsnrY': { unit: 'dB', better: 'higher', floor: 0.4, label: 'Hard stretch: dark area PSNR' },
    'hard.bitrateMbps': { unit: 'Mbps', better: 'same', floor: 6, label: 'Hard stretch: video bit rate' },

    // Smoothness of the saved replay.
    'smooth.uniqueFps': { unit: 'fps', better: 'higher', floor: 0.5, label: 'Unique frames a second' },
    'smooth.repeatPct': { unit: '%', better: 'lower', floor: 0.3, label: 'Repeated frames' },
    'smooth.onCadencePct': { unit: '%', better: 'higher', floor: 0.5, label: 'Frames on the expected step' },
    'smooth.longestHoldMs': { unit: 'ms', better: 'lower', floor: 8.4, label: 'Longest held frame' },
    'smooth.cadenceMeanAbsMs': { unit: 'ms', better: 'lower', floor: 0.1, label: 'Cadence error, mean' },
    'smooth.cadenceP99AbsMs': { unit: 'ms', better: 'lower', floor: 1.0, label: 'Cadence error, 99th percentile' },
    'smooth.tsErrorP99Ms': { unit: 'ms', better: 'lower', floor: 1.0, label: 'Timestamp error, 99th percentile' },
    'smooth.tsDriftMsPerMin': { unit: 'ms/min', better: 'same', floor: 1.0, label: 'Timestamp drift' },
    'smooth.ptsIrregular': { unit: 'frames', better: 'lower', floor: 0, label: 'Frames off the constant frame rate' },
    'smooth.backwards': { unit: 'frames', better: 'lower', floor: 0, gate: { max: 0 }, label: 'Frames out of order' },
    'smooth.invalidMarkers': { unit: 'frames', better: null, label: 'Unreadable frame markers' },

    // Sound against picture in the saved replay.
    'sync.lagMeanMs': { unit: 'ms', better: 'same', floor: 5, gate: { min: -80, max: 80 }, label: 'Audio lag, mean' },
    'sync.lagSdMs': { unit: 'ms', better: 'lower', floor: 2, label: 'Audio lag, spread' },
    'sync.lagLastMs': { unit: 'ms', better: 'same', floor: 6, label: 'Audio lag at the last click' },
    'sync.lagDriftMsPerMin': { unit: 'ms/min', better: 'same', floor: 6, label: 'Audio lag drift' },
    'sync.clicks': { unit: '', better: null, gate: { min: 5 }, label: 'Clicks measured' },

    // The saved replay as a file.
    'replay.playable': { unit: '', better: null, gate: { min: 1 }, label: 'Decodes without errors (1 = yes)' },
    'replay.durationS': { unit: 's', better: 'higher', floor: 0.6, label: 'Length' },
    'replay.tailGapMs': { unit: 'ms', better: 'lower', floor: 25, gate: { max: 500 }, label: 'Newest footage missing at the end' },
    'replay.audioMinusVideoMs': { unit: 'ms', better: 'same', floor: 15, gate: { min: -100, max: 100 }, label: 'Audio end minus video end' },

    // A recording started and stopped at known moments.
    'recording.playable': { unit: '', better: null, gate: { min: 1 }, label: 'Decodes without errors (1 = yes)' },
    'recording.startLatencyMs': { unit: 'ms', better: 'lower', floor: 12, gate: { max: 250 }, label: 'Start: first frame after the command' },
    // Reverie ends a recording where its sound ends, about 190 ms before
    // the stop command on this PC; the limit leaves room above that.
    'recording.endGapMs': { unit: 'ms', better: 'lower', floor: 12, gate: { max: 400 }, label: 'End: footage missing before the stop' },
    'recording.durationErrorMs': { unit: 'ms', better: 'same', floor: 20, label: 'Length minus the time recorded' },
    'recording.audioMinusVideoMs': { unit: 'ms', better: 'same', floor: 15, gate: { min: -100, max: 100 }, label: 'Audio end minus video end' },
    'recording.lagMeanMs': { unit: 'ms', better: 'same', floor: 5, gate: { min: -80, max: 80 }, label: 'Audio lag, mean' },
    'recording.lagLastMs': { unit: 'ms', better: 'same', floor: 6, label: 'Audio lag at the last click' },
    'recording.uniqueFps': { unit: 'fps', better: 'higher', floor: 0.5, label: 'Unique frames a second' },
    'recording.repeatPct': { unit: '%', better: 'lower', floor: 0.3, label: 'Repeated frames' },

    // What recording costs, measured while only the replay buffer runs.
    'cost.gpuPct': { unit: '%', better: 'lower', floor: 1.5, label: 'GPU use (whole card)' },
    'cost.gpuPctOverOff': { unit: 'pp', better: 'lower', floor: 1.5, label: 'GPU use over recording off' },
    'cost.encoderPct': { unit: '%', better: 'lower', floor: 1.5, label: 'NVENC use' },
    // More or fewer than one is the recorder's doing: another program's
    // session stops the run before it gets here.
    'cost.encoderSessions': { unit: '', better: null, gate: { min: 0.98, max: 1.02 }, label: 'Video encoder sessions open' },
    'cost.gpuPowerW': { unit: 'W', better: null, label: 'GPU power' },
    'cost.gpuPowerWOverOff': { unit: 'W', better: 'lower', floor: 6, label: 'GPU power over recording off' },
    'cost.gpuClockMHz': { unit: 'MHz', better: null, label: 'GPU clock' },
    'cost.recorderCpuCores': { unit: 'cores', better: 'lower', floor: 0.02, label: 'Recorder CPU' },
    'cost.recorderWorkingMiB': { unit: 'MiB', better: 'lower', floor: 20, label: 'Recorder RAM (working set)' },
    'cost.recorderPrivateMiB': { unit: 'MiB', better: 'lower', floor: 20, label: 'Recorder RAM (private)' },
    'cost.recorderGpu3dPct': { unit: '%', better: 'lower', floor: 1.0, label: 'Recorder GPU 3D engine' },
    'cost.recorderGpuEncodePct': { unit: '%', better: 'lower', floor: 1.5, label: 'Recorder GPU encode engine' },
    'cost.recorderGpuCopyPct': { unit: '%', better: null, label: 'Recorder GPU copy engine' },
    'cost.systemCpuPct': { unit: '%', better: null, label: 'System CPU' },
    // Added after the 0.5.2 comparison with NVIDIA; absent from older runs
    // and baselines. dwm is the desktop compositor, sampled in every run.
    'cost.gpuMemoryMiB': { unit: 'MiB', better: null, optional: true, label: 'GPU memory in use (whole card)' },
    'cost.gpuMemoryMiBOverOff': { unit: 'MiB', better: 'lower', floor: 64, optional: true, label: 'GPU memory over recording off' },
    'cost.availableMiB': { unit: 'MiB', better: null, optional: true, label: 'RAM available to programs' },
    'cost.availableMiBDropOverOff': { unit: 'MiB', better: 'lower', floor: 64, optional: true, label: 'RAM available to programs: drop from recording off' },
    'cost.dwmCpuCores': { unit: 'cores', better: null, optional: true, label: 'Compositor (dwm) CPU' },
    'cost.dwmCpuCoresOverOff': { unit: 'cores', better: 'lower', floor: 0.02, optional: true, label: 'Compositor (dwm) CPU over recording off' },
    'cost.dwmGpu3dPct': { unit: '%', better: null, optional: true, label: 'Compositor (dwm) GPU 3D engine' },
    'cost.dwmGpu3dPctOverOff': { unit: 'pp', better: 'lower', floor: 1.0, optional: true, label: 'Compositor (dwm) GPU 3D engine over recording off' },
    // Added after the overhead investigation of 16 December 2026. The card's
    // total moves with every other program; these are each process's own,
    // from Windows' per-process counter. dwm's includes the capture buffers
    // it shares with the recorder, which the recorder's counts as well.
    'cost.recorderGpuDedicatedMiB': { unit: 'MiB', better: 'lower', floor: 32, optional: true, label: 'Recorder video memory (its own)' },
    'cost.dwmGpuDedicatedMiB': { unit: 'MiB', better: null, optional: true, label: 'Compositor (dwm) video memory' },
    'cost.dwmGpuDedicatedMiBOverOff': { unit: 'MiB', better: null, optional: true, label: 'Compositor (dwm) video memory over recording off' },
    'cost.systemCpuPctOverOff': { unit: 'pp', better: 'lower', floor: 1.0, label: 'System CPU over recording off' },
    'cost.sourceFps': { unit: 'fps', better: 'higher', floor: 1.0, label: 'Workload FPS' },
    'cost.sourceLow1Fps': { unit: 'fps', better: 'higher', floor: 2.0, label: 'Workload 1% low' },
    'cost.sourceP99Ms': { unit: 'ms', better: 'lower', floor: 0.3, label: 'Workload frame time, 99th percentile' },
    'cost.sourceLateFrames': { unit: 'frames', better: 'lower', floor: 3, label: 'Workload frames over 1.5x the usual time' },
    'cost.sourceMissedSeconds': { unit: 's', better: 'lower', floor: 1, gate: { max: 3 }, label: 'Seconds the workload ran 2% or more off its rate' },
    'cost.fpsLossPct': { unit: '%', better: 'lower', floor: 1.0, label: 'Workload FPS lost to recording' },
    'cost.low1LossPct': { unit: '%', better: 'lower', floor: 2.5, label: 'Workload 1% low lost to recording' },

    // Recording off, for reference.
    'off.gpuPct': { unit: '%', better: null, label: 'Recording off: GPU use' },
    'off.gpuPowerW': { unit: 'W', better: null, label: 'Recording off: GPU power' },
    'off.systemCpuPct': { unit: '%', better: null, label: 'Recording off: system CPU' },
    'off.sourceFps': { unit: 'fps', better: null, label: 'Recording off: workload FPS' },
    'off.sourceLow1Fps': { unit: 'fps', better: null, label: 'Recording off: workload 1% low' },
    'off.sourceP99Ms': { unit: 'ms', better: null, label: 'Recording off: frame time, 99th percentile' },
    'off.sourceLateFrames': { unit: 'frames', better: null, optional: true, label: 'Recording off: frames over 1.5x the usual time' },
    'off.encoderPct': { unit: '%', better: null, optional: true, label: 'Recording off: NVENC use' },
    'off.gpuMemoryMiB': { unit: 'MiB', better: null, optional: true, label: 'Recording off: GPU memory in use' },
    'off.availableMiB': { unit: 'MiB', better: null, optional: true, label: 'Recording off: RAM available to programs' },
    'off.dwmCpuCores': { unit: 'cores', better: null, optional: true, label: 'Recording off: compositor (dwm) CPU' },
    'off.dwmGpu3dPct': { unit: '%', better: null, optional: true, label: 'Recording off: compositor (dwm) GPU 3D engine' },
    'off.dwmGpuDedicatedMiB': { unit: 'MiB', better: null, optional: true, label: 'Recording off: compositor (dwm) video memory' },

    // The recorder's own account, from its log. Reverie logs its counters once
    // a minute, so a pass, which is shorter, has none of them, only
    // logErrors and logWarnings (a pipeline restart is an error in the log and
    // a lost capture a warning) and the saved replay's thrownPerSecond and
    // twoBuffersPct.
    'health.pipelineRestarts': { unit: '', better: 'lower', floor: 0, gate: { max: 0 }, label: 'Video pipeline restarts' },
    'health.encoderStarts': { unit: '', better: null, label: 'Encoder starts' },
    'health.skips': { unit: '', better: 'lower', floor: 0, label: 'Tick skips' },
    'health.lateTicks': { unit: '', better: 'lower', floor: 2, label: 'Late ticks' },
    'health.audioLost': { unit: '', better: 'lower', floor: 0, gate: { max: 0 }, label: 'Audio captures lost' },
    'health.logErrors': { unit: '', better: 'lower', floor: 0, gate: { max: 0 }, label: 'Errors in the log' },
    'health.logWarnings': { unit: '', better: 'lower', floor: 0, label: 'Warnings in the log' },
    // How long Reverie had two capture buffers free in the saved replay
    // (analyze.cjs, `buffers`). Not judged: it is how the pass went, and it
    // explains moves in GPU use, power and the compositor's cost.
    'health.thrownPerSecond': { unit: '/s', better: null, optional: true, label: 'Frames thrown away a second in the saved replay' },
    'health.twoBuffersPct': { unit: '%', better: null, optional: true, label: 'Share of the saved replay with two capture buffers free (estimate)' },
};

// These scores are absent from older runs. Matched scores apply only
// when the measured matrix differs from the usual reference.
for (const group of ['quality', 'easy', 'hard']) {
    const psnr = METRICS[`${group}.psnrY`];
    METRICS[`${group}.coveredFrames`] = { unit: 'frames', better: null, label: 'Static text covered' };
    for (const [key, suffix] of [['NoCorner', 'without top right'], ['Matched', 'matched matrix'], ['MatchedNoCorner', 'matched matrix without top right']]) {
        METRICS[`${group}.psnrY${key}`] = { ...psnr, optional: true, label: `${psnr.label}, ${suffix}` };
    }
    for (const name of ['detail', 'dark', 'grain', 'hud']) {
        const key = `${group}.${name}PsnrY`;
        const spec = METRICS[key] || METRICS[`quality.${name}PsnrY`];
        METRICS[`${key}Matched`] = { ...spec, optional: true, label: `${spec.label}, matched matrix` };
    }
}

function describe(key) {
    const name = key.slice(key.indexOf('.') + 1);
    return METRICS[name] || { unit: '', better: null, label: name };
}

module.exports = { METRICS, describe };
