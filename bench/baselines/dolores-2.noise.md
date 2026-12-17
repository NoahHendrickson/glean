# Noise: 3 passes of glean 0.4.6 on Dolores-2

2026-12-14T06:50:17.508Z. NVIDIA GeForce RTX 5090, driver 621.47, 2560x1440 at 240 Hz. AV1, 120 fps, 150 Mbps, 20 s replay.

Each metric over passes of one unchanged build.
Tolerance is how far a later run may move before it is flagged: the largest of the metric's floor, 3 standard deviations, and the whole range seen here.

| Metric | Median | SD | Min | Max | Tolerance |
|---|---:|---:|---:|---:|---:|
| `pace240.cost.encoderPct` NVENC use | 8.13 % | 0.0814 | 8.00 | 8.15 | 1.50 |
| `pace240.cost.fpsLossPct` Workload FPS lost to recording | 0.0 % | 0.0 | 0.0 | 0.0 | 1.00 |
| `pace240.cost.gpuPct` GPU use (whole card) | 42.31 % | 0.5689 | 41.44 | 42.51 | 1.71 |
| `pace240.cost.gpuPctOverOff` GPU use over recording off | 8.77 pp | 0.1908 | 8.61 | 8.99 | 1.50 |
| `pace240.cost.gpuPowerWOverOff` GPU power over recording off | 22.70 W | 0.4933 | 21.90 | 22.80 | 6.00 |
| `pace240.cost.low1LossPct` Workload 1% low lost to recording | 1.68 % | 1.49 | 1.61 | 4.23 | 4.48 |
| `pace240.cost.recorderCpuCores` Recorder CPU | 0.0689 cores | 0.0082 | 0.0665 | 0.0817 | 0.0246 |
| `pace240.cost.recorderGpu3dPct` Recorder GPU 3D engine | 3.05 % | 0.0945 | 3.01 | 3.19 | 1.00 |
| `pace240.cost.recorderGpuEncodePct` Recorder GPU encode engine | 25.03 % | 0.2023 | 24.69 | 25.05 | 1.50 |
| `pace240.cost.recorderPrivateMiB` Recorder RAM (private) | 425.3 MiB | 1.47 | 424.3 | 427.2 | 20.00 |
| `pace240.cost.recorderWorkingMiB` Recorder RAM (working set) | 186.6 MiB | 1.36 | 186.5 | 188.9 | 20.00 |
| `pace240.cost.sourceFps` Workload FPS | 240.0 fps | 0.0058 | 240.0 | 240.0 | 1.00 |
| `pace240.cost.sourceLateFrames` Workload frames over 1.5x the usual time | 0.0 frames | 0.0 | 0.0 | 0.0 | 3.00 |
| `pace240.cost.sourceLow1Fps` Workload 1% low | 220.3 fps | 3.77 | 213.9 | 220.6 | 11.31 |
| `pace240.cost.sourceMissedSeconds` Seconds the workload ran 2% or more off its rate | 0.0 s | 0.0 | 0.0 | 0.0 | 1.00 |
| `pace240.cost.sourceP99Ms` Workload frame time, 99th percentile | 4.49 ms | 0.0516 | 4.47 | 4.57 | 0.30 |
| `pace240.cost.systemCpuPctOverOff` System CPU over recording off | 1.59 pp | 1.98 | 0.090 | 4.01 | 5.93 |
| `pace240.easy.bitrateMbps` Easy stretch: video bit rate | 102.5 Mbps | 0.0709 | 102.5 | 102.6 | 6.00 |
| `pace240.easy.darkPsnrY` Easy stretch: dark area PSNR | 49.47 dB | 0.0382 | 49.47 | 49.53 | 0.40 |
| `pace240.easy.detailPsnrY` Easy stretch: fine detail PSNR | 48.19 dB | 0.1215 | 48.19 | 48.40 | 0.40 |
| `pace240.easy.psnrY` Easy stretch: PSNR (luma) | 48.38 dB | 0.0941 | 48.38 | 48.55 | 0.30 |
| `pace240.easy.ssim` Easy stretch: SSIM | 0.9999  | 0.0 | 0.9999 | 0.9999 | 0.0020 |
| `pace240.easy.vmaf` Easy stretch: VMAF, mean | 98.58  | 0.0456 | 98.50 | 98.58 | 0.50 |
| `pace240.easy.vmafP05` Easy stretch: VMAF, worst 5% of frames | 97.79  | 0.0167 | 97.79 | 97.82 | 1.00 |
| `pace240.hard.bitrateMbps` Hard stretch: video bit rate | 150.9 Mbps | 0.0252 | 150.9 | 150.9 | 6.00 |
| `pace240.hard.darkPsnrY` Hard stretch: dark area PSNR | 44.19 dB | 0.0119 | 44.18 | 44.21 | 0.40 |
| `pace240.hard.detailPsnrY` Hard stretch: fine detail PSNR | 34.57 dB | 0.0113 | 34.57 | 34.59 | 0.40 |
| `pace240.hard.psnrY` Hard stretch: PSNR (luma) | 31.86 dB | 0.0078 | 31.86 | 31.87 | 0.30 |
| `pace240.hard.ssim` Hard stretch: SSIM | 0.9947  | 0.0 | 0.9947 | 0.9947 | 0.0020 |
| `pace240.hard.vmaf` Hard stretch: VMAF, mean | 99.99  | 0.0 | 99.99 | 99.99 | 0.50 |
| `pace240.hard.vmafP05` Hard stretch: VMAF, worst 5% of frames | 100.0  | 0.0 | 100.0 | 100.0 | 1.00 |
| `pace240.health.logErrors` Errors in the log | 0.0  | 0.0 | 0.0 | 0.0 | 0.0 |
| `pace240.health.logWarnings` Warnings in the log | 0.0  | 0.0 | 0.0 | 0.0 | 0.0 |
| `pace240.quality.bitrateMbps` Video bit rate | 128.8 Mbps | 0.0289 | 128.8 | 128.8 | 4.00 |
| `pace240.quality.darkPsnrY` Dark area: PSNR | 46.08 dB | 0.0074 | 46.07 | 46.09 | 0.30 |
| `pace240.quality.darkSsim` Dark area: SSIM | 0.9766  | 0.0 | 0.9765 | 0.9766 | 0.0030 |
| `pace240.quality.detailPsnrY` Fine detail: PSNR | 37.40 dB | 0.0095 | 37.39 | 37.41 | 0.30 |
| `pace240.quality.detailSsim` Fine detail: SSIM | 0.9792  | 0.0001 | 0.9791 | 0.9793 | 0.0030 |
| `pace240.quality.grainPsnrY` Grain: PSNR | 37.68 dB | 0.030 | 37.65 | 37.71 | 0.30 |
| `pace240.quality.grainSsim` Grain: SSIM | 0.9727  | 0.0002 | 0.9725 | 0.9728 | 0.0050 |
| `pace240.quality.hudPsnrY` Static text: PSNR | 23.85 dB | 0.0340 | 23.82 | 23.89 | 0.30 |
| `pace240.quality.hudSsim` Static text: SSIM | 0.9727  | 0.0002 | 0.9725 | 0.9729 | 0.0020 |
| `pace240.quality.peakSecondMbps` Video bit rate, busiest second | 154.8 Mbps | 0.2875 | 154.7 | 155.2 | 8.00 |
| `pace240.quality.psnrY` PSNR (luma) | 34.78 dB | 0.0067 | 34.77 | 34.79 | 0.250 |
| `pace240.quality.ssim` SSIM | 0.9973  | 0.0 | 0.9973 | 0.9973 | 0.0020 |
| `pace240.quality.vmaf` VMAF, mean | 99.28  | 0.0228 | 99.24 | 99.28 | 0.50 |
| `pace240.quality.vmafP05` VMAF, worst 5% of frames | 97.83  | 0.0129 | 97.83 | 97.85 | 1.00 |
| `pace240.recording.audioMinusVideoMs` Audio end minus video end | -0.330 ms | 0.0 | -0.330 | -0.330 | 15.00 |
| `pace240.recording.durationErrorMs` Length minus the time recorded | -163.9 ms | 1.95 | -166.2 | -162.3 | 20.00 |
| `pace240.recording.endGapMs` End: footage missing before the stop | 170.7 ms | 2.44 | 166.6 | 170.9 | 12.00 |
| `pace240.recording.lagLastMs` Audio lag at the last click | -8.90 ms | 1.33 | -10.41 | -7.75 | 6.00 |
| `pace240.recording.lagMeanMs` Audio lag, mean | -11.02 ms | 0.6531 | -11.08 | -9.92 | 5.00 |
| `pace240.recording.repeatPct` Repeated frames | 0.0 % | 0.0 | 0.0 | 0.0 | 0.30 |
| `pace240.recording.startLatencyMs` Start: first frame after the command | -3.91 ms | 4.40 | -8.79 | 0.0 | 13.21 |
| `pace240.recording.uniqueFps` Unique frames a second | 120.0 fps | 0.0 | 120.0 | 120.0 | 0.50 |
| `pace240.replay.audioMinusVideoMs` Audio end minus video end | 0.0 ms | 0.0 | 0.0 | 0.0 | 15.00 |
| `pace240.replay.durationS` Length | 20.79 s | 0.0057 | 20.78 | 20.79 | 0.60 |
| `pace240.replay.tailGapMs` Newest footage missing at the end | -278.8 ms | 4.16 | -283.4 | -275.1 | 25.00 |
| `pace240.smooth.backwards` Frames out of order | 0.0 frames | 0.0 | 0.0 | 0.0 | 0.0 |
| `pace240.smooth.cadenceMeanAbsMs` Cadence error, mean | 0.0920 ms | 0.0716 | 0.0790 | 0.2090 | 0.2148 |
| `pace240.smooth.cadenceP99AbsMs` Cadence error, 99th percentile | 0.4110 ms | 2.22 | 0.3560 | 4.22 | 6.65 |
| `pace240.smooth.longestHoldMs` Longest held frame | 8.33 ms | 0.0 | 8.33 | 8.33 | 8.40 |
| `pace240.smooth.onCadencePct` Frames on the expected step | 99.48 % | 2.06 | 95.99 | 99.64 | 6.18 |
| `pace240.smooth.ptsIrregular` Frames off the constant frame rate | 0.0 frames | 0.0 | 0.0 | 0.0 | 0.0 |
| `pace240.smooth.repeatPct` Repeated frames | 0.0 % | 0.0 | 0.0 | 0.0 | 0.30 |
| `pace240.smooth.tsDriftMsPerMin` Timestamp drift | -1.75 ms/min | 3.53 | -6.64 | 0.2140 | 10.59 |
| `pace240.smooth.tsErrorP99Ms` Timestamp error, 99th percentile | 2.72 ms | 0.1991 | 2.60 | 2.99 | 1.00 |
| `pace240.smooth.uniqueFps` Unique frames a second | 120.0 fps | 0.0 | 120.0 | 120.0 | 0.50 |
| `pace240.sync.lagDriftMsPerMin` Audio lag drift | 0.530 ms/min | 4.01 | -1.22 | 6.43 | 12.02 |
| `pace240.sync.lagLastMs` Audio lag at the last click | -9.69 ms | 0.9102 | -10.63 | -8.81 | 6.00 |
| `pace240.sync.lagMeanMs` Audio lag, mean | -10.45 ms | 0.6503 | -11.29 | -10.01 | 5.00 |
| `pace240.sync.lagSdMs` Audio lag, spread | 1.03 ms | 0.1943 | 0.770 | 1.15 | 2.00 |
