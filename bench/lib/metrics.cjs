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
    'quality.bitrateMbps': { unit: 'Mbps', better: 'lower', floor: 4, label: 'Video bit rate' },
    'quality.guessedFrames': { unit: 'frames', better: null, label: 'Frames scored without a readable marker' },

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
    'record.playable': { unit: '', better: null, gate: { min: 1 }, label: 'Decodes without errors (1 = yes)' },
    'record.startLatencyMs': { unit: 'ms', better: 'lower', floor: 12, gate: { max: 250 }, label: 'Start: first frame after the command' },
    'record.endGapMs': { unit: 'ms', better: 'lower', floor: 12, gate: { max: 250 }, label: 'End: footage missing before the stop' },
    'record.durationErrorMs': { unit: 'ms', better: 'same', floor: 20, label: 'Length minus the time recorded' },
    'record.audioMinusVideoMs': { unit: 'ms', better: 'same', floor: 15, gate: { min: -100, max: 100 }, label: 'Audio end minus video end' },
    'record.lagMeanMs': { unit: 'ms', better: 'same', floor: 5, gate: { min: -80, max: 80 }, label: 'Audio lag, mean' },
    'record.lagLastMs': { unit: 'ms', better: 'same', floor: 6, label: 'Audio lag at the last click' },
    'record.uniqueFps': { unit: 'fps', better: 'higher', floor: 0.5, label: 'Unique frames a second' },
    'record.repeatPct': { unit: '%', better: 'lower', floor: 0.3, label: 'Repeated frames' },

    // What recording costs, measured while only the replay buffer runs.
    'cost.gpuPct': { unit: '%', better: 'lower', floor: 1.5, label: 'GPU use (whole card)' },
    'cost.gpuPctOverOff': { unit: 'pp', better: 'lower', floor: 1.5, label: 'GPU use over recording off' },
    'cost.encoderPct': { unit: '%', better: 'lower', floor: 1.5, label: 'NVENC use' },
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
    'cost.systemCpuPctOverOff': { unit: 'pp', better: 'lower', floor: 1.0, label: 'System CPU over recording off' },
    'cost.sourceFps': { unit: 'fps', better: 'higher', floor: 1.0, label: 'Workload FPS' },
    'cost.sourceLow1Fps': { unit: 'fps', better: 'higher', floor: 2.0, label: 'Workload 1% low' },
    'cost.sourceP99Ms': { unit: 'ms', better: 'lower', floor: 0.3, label: 'Workload frame time, 99th percentile' },
    'cost.sourceLateFrames': { unit: 'frames', better: 'lower', floor: 3, label: 'Workload frames over 1.5x the usual time' },
    'cost.fpsLossPct': { unit: '%', better: 'lower', floor: 1.0, label: 'Workload FPS lost to recording' },
    'cost.low1LossPct': { unit: '%', better: 'lower', floor: 2.5, label: 'Workload 1% low lost to recording' },

    // Recording off, for reference.
    'off.gpuPct': { unit: '%', better: null, label: 'Recording off: GPU use' },
    'off.gpuPowerW': { unit: 'W', better: null, label: 'Recording off: GPU power' },
    'off.systemCpuPct': { unit: '%', better: null, label: 'Recording off: system CPU' },
    'off.sourceFps': { unit: 'fps', better: null, label: 'Recording off: workload FPS' },
    'off.sourceLow1Fps': { unit: 'fps', better: null, label: 'Recording off: workload 1% low' },
    'off.sourceP99Ms': { unit: 'ms', better: null, label: 'Recording off: frame time, 99th percentile' },

    // The recorder's own account, from its log.
    'health.pipelineRestarts': { unit: '', better: 'lower', floor: 0, gate: { max: 0 }, label: 'Video pipeline restarts' },
    'health.encoderStarts': { unit: '', better: null, label: 'Encoder starts' },
    'health.skips': { unit: '', better: 'lower', floor: 0, label: 'Tick skips' },
    'health.lateTicks': { unit: '', better: 'lower', floor: 2, label: 'Late ticks' },
    'health.audioLost': { unit: '', better: 'lower', floor: 0, gate: { max: 0 }, label: 'Audio captures lost' },
    'health.logErrors': { unit: '', better: 'lower', floor: 0, gate: { max: 0 }, label: 'Errors in the log' },
    'health.logWarnings': { unit: '', better: 'lower', floor: 0, label: 'Warnings in the log' },
};

function describe(key) {
    const name = key.slice(key.indexOf('.') + 1);
    return METRICS[name] || { unit: '', better: null, label: name };
}

module.exports = { METRICS, describe };
