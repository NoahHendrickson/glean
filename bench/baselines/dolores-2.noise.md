# Noise: 3 passes of glean 0.4.3 on Dolores-2

2026-12-13T05:10:34.272Z. NVIDIA GeForce RTX 5090, driver 621.47, 2560x1440 at 240 Hz. AV1, 120 fps, 150 Mbps, 20 s replay.

Each metric over passes of one unchanged build.
Tolerance is how far a later run may move before it is flagged: the largest of the metric's floor, 3 standard deviations, and the whole range seen here.

| Metric | Median | SD | Min | Max | Tolerance |
|---|---:|---:|---:|---:|---:|
| `pace240.cost.encoderPct` NVENC use | 8.05 % | 0.1097 | 8.00 | 8.21 | 1.50 |
| `pace240.cost.fpsLossPct` Workload FPS lost to recording | 0.0 % | 0.0 | 0.0 | 0.0 | 1.00 |
| `pace240.cost.gpuPct` GPU use (whole card) | 39.21 % | 0.1710 | 39.18 | 39.49 | 1.50 |
| `pace240.cost.gpuPctOverOff` GPU use over recording off | 6.85 pp | 0.1168 | 6.70 | 6.93 | 1.50 |
| `pace240.cost.gpuPowerWOverOff` GPU power over recording off | 19.80 W | 0.40 | 19.40 | 20.20 | 6.00 |
| `pace240.cost.low1LossPct` Workload 1% low lost to recording | 3.18 % | 0.2994 | 3.11 | 3.66 | 2.50 |
| `pace240.cost.recorderCpuCores` Recorder CPU | 0.0393 cores | 0.0157 | 0.0208 | 0.0521 | 0.0471 |
| `pace240.cost.recorderGpu3dPct` Recorder GPU 3D engine | 3.01 % | 0.0416 | 2.95 | 3.03 | 1.00 |
| `pace240.cost.recorderGpuEncodePct` Recorder GPU encode engine | 24.77 % | 0.1185 | 24.76 | 24.97 | 1.50 |
| `pace240.cost.recorderPrivateMiB` Recorder RAM (private) | 424.9 MiB | 0.5568 | 424.2 | 425.3 | 20.00 |
| `pace240.cost.recorderWorkingMiB` Recorder RAM (working set) | 185.9 MiB | 0.0577 | 185.8 | 185.9 | 20.00 |
| `pace240.cost.sourceFps` Workload FPS | 240.0 fps | 0.0 | 240.0 | 240.0 | 1.00 |
| `pace240.cost.sourceLateFrames` Workload frames over 1.5x the usual time | 0.0 frames | 0.0 | 0.0 | 0.0 | 3.00 |
| `pace240.cost.sourceLow1Fps` Workload 1% low | 216.8 fps | 1.32 | 214.6 | 217.0 | 3.97 |
| `pace240.cost.sourceMissedSeconds` Seconds the workload ran 2% or more off its rate | 0.0 s | 0.0 | 0.0 | 0.0 | 1.00 |
| `pace240.cost.sourceP99Ms` Workload frame time, 99th percentile | 4.55 ms | 0.0062 | 4.55 | 4.56 | 0.30 |
| `pace240.cost.systemCpuPctOverOff` System CPU over recording off | 0.390 pp | 1.92 | -0.430 | 3.22 | 5.75 |
| `pace240.easy.bitrateMbps` Easy stretch: video bit rate | 148.5 Mbps | 0.9053 | 147.4 | 149.2 | 6.00 |
| `pace240.easy.darkPsnrY` Easy stretch: dark area PSNR | 52.05 dB | 0.0767 | 52.00 | 52.15 | 0.40 |
| `pace240.easy.detailPsnrY` Easy stretch: fine detail PSNR | 49.57 dB | 0.1917 | 49.41 | 49.79 | 0.5751 |
| `pace240.easy.psnrY` Easy stretch: PSNR (luma) | 50.10 dB | 0.1615 | 49.94 | 50.27 | 0.4845 |
| `pace240.easy.ssim` Easy stretch: SSIM | 0.9999  | 0.0 | 0.9999 | 0.9999 | 0.0020 |
| `pace240.easy.vmaf` Easy stretch: VMAF, mean | 98.54  | 0.0454 | 98.49 | 98.58 | 0.50 |
| `pace240.easy.vmafP05` Easy stretch: VMAF, worst 5% of frames | 97.64  | 0.1965 | 97.56 | 97.93 | 1.00 |
| `pace240.hard.bitrateMbps` Hard stretch: video bit rate | 149.3 Mbps | 0.4046 | 149.2 | 149.9 | 6.00 |
| `pace240.hard.darkPsnrY` Hard stretch: dark area PSNR | 44.32 dB | 0.0231 | 44.30 | 44.35 | 0.40 |
| `pace240.hard.detailPsnrY` Hard stretch: fine detail PSNR | 34.69 dB | 0.1368 | 34.64 | 34.90 | 0.4104 |
| `pace240.hard.psnrY` Hard stretch: PSNR (luma) | 31.76 dB | 0.0240 | 31.75 | 31.80 | 0.30 |
| `pace240.hard.ssim` Hard stretch: SSIM | 0.9945  | 0.0 | 0.9945 | 0.9946 | 0.0020 |
| `pace240.hard.vmaf` Hard stretch: VMAF, mean | 99.99  | 0.1487 | 99.73 | 99.99 | 0.50 |
| `pace240.hard.vmafP05` Hard stretch: VMAF, worst 5% of frames | 100.0  | 0.0 | 100.0 | 100.0 | 1.00 |
| `pace240.health.logErrors` Errors in the log | 0.0  | 0.0 | 0.0 | 0.0 | 0.0 |
| `pace240.health.logWarnings` Warnings in the log | 0.0  | 0.0 | 0.0 | 0.0 | 0.0 |
| `pace240.quality.bitrateMbps` Video bit rate | 150.0 Mbps | 0.2536 | 149.9 | 150.4 | 4.00 |
| `pace240.quality.darkPsnrY` Dark area: PSNR | 46.64 dB | 0.0276 | 46.64 | 46.69 | 0.30 |
| `pace240.quality.darkSsim` Dark area: SSIM | 0.9795  | 0.0001 | 0.9794 | 0.9797 | 0.0030 |
| `pace240.quality.detailPsnrY` Fine detail: PSNR | 37.56 dB | 0.1356 | 37.51 | 37.77 | 0.4068 |
| `pace240.quality.detailSsim` Fine detail: SSIM | 0.9802  | 0.0006 | 0.980 | 0.9811 | 0.0030 |
| `pace240.quality.grainPsnrY` Grain: PSNR | 37.67 dB | 0.0057 | 37.67 | 37.68 | 0.30 |
| `pace240.quality.grainSsim` Grain: SSIM | 0.9725  | 0.0 | 0.9725 | 0.9726 | 0.0050 |
| `pace240.quality.hudPsnrY` Static text: PSNR | 23.61 dB | 0.0208 | 23.58 | 23.62 | 0.30 |
| `pace240.quality.hudSsim` Static text: SSIM | 0.9712  | 0.0002 | 0.9709 | 0.9712 | 0.0020 |
| `pace240.quality.peakSecondMbps` Video bit rate, busiest second | 159.9 Mbps | 3.85 | 156.5 | 164.2 | 11.54 |
| `pace240.quality.psnrY` PSNR (luma) | 34.71 dB | 0.0254 | 34.69 | 34.74 | 0.250 |
| `pace240.quality.ssim` SSIM | 0.9972  | 0.0 | 0.9972 | 0.9972 | 0.0020 |
| `pace240.quality.vmaf` VMAF, mean | 99.24  | 0.0748 | 99.14 | 99.28 | 0.50 |
| `pace240.quality.vmafP05` VMAF, worst 5% of frames | 97.68  | 0.1745 | 97.65 | 97.97 | 1.00 |
| `pace240.recording.audioMinusVideoMs` Audio end minus video end | -0.330 ms | 0.0 | -0.330 | -0.330 | 15.00 |
| `pace240.recording.durationErrorMs` Length minus the time recorded | -174.7 ms | 9.61 | -178.5 | -160.3 | 28.82 |
| `pace240.recording.endGapMs` End: footage missing before the stop | 187.2 ms | 11.92 | 166.7 | 187.4 | 35.75 |
| `pace240.recording.lagLastMs` Audio lag at the last click | -10.25 ms | 0.2470 | -10.44 | -9.95 | 6.00 |
| `pace240.recording.lagMeanMs` Audio lag, mean | -10.14 ms | 1.73 | -13.12 | -10.10 | 5.20 |
| `pace240.recording.repeatPct` Repeated frames | 0.0 % | 0.4480 | 0.0 | 0.7760 | 1.34 |
| `pace240.recording.startLatencyMs` Start: first frame after the command | -4.06 ms | 4.10 | -8.20 | 0.0 | 12.30 |
| `pace240.recording.uniqueFps` Unique frames a second | 120.0 fps | 0.5618 | 119.0 | 120.0 | 1.69 |
| `pace240.replay.audioMinusVideoMs` Audio end minus video end | 0.0 ms | 0.0 | 0.0 | 0.0 | 15.00 |
| `pace240.replay.durationS` Length | 20.63 s | 0.0154 | 20.62 | 20.65 | 0.60 |
| `pace240.replay.tailGapMs` Newest footage missing at the end | -287.5 ms | 2.49 | -287.8 | -283.3 | 25.00 |
| `pace240.smooth.backwards` Frames out of order | 0.0 frames | 0.0 | 0.0 | 0.0 | 0.0 |
| `pace240.smooth.cadenceMeanAbsMs` Cadence error, mean | 0.5260 ms | 0.4832 | 0.2990 | 1.23 | 1.45 |
| `pace240.smooth.cadenceP99AbsMs` Cadence error, 99th percentile | 8.33 ms | 0.1252 | 8.16 | 8.40 | 1.00 |
| `pace240.smooth.longestHoldMs` Longest held frame | 16.67 ms | 0.0 | 16.67 | 16.67 | 8.40 |
| `pace240.smooth.onCadencePct` Frames on the expected step | 90.15 % | 7.34 | 82.66 | 97.33 | 22.01 |
| `pace240.smooth.ptsIrregular` Frames off the constant frame rate | 1.00 frames | 0.5774 | 1.00 | 2.00 | 1.73 |
| `pace240.smooth.repeatPct` Repeated frames | 1.33 % | 2.53 | 0.5250 | 5.25 | 7.59 |
| `pace240.smooth.tsDriftMsPerMin` Timestamp drift | -12.39 ms/min | 7.36 | -20.75 | -6.08 | 22.07 |
| `pace240.smooth.tsErrorP99Ms` Timestamp error, 99th percentile | 5.77 ms | 0.5250 | 5.70 | 6.64 | 1.58 |
| `pace240.smooth.uniqueFps` Unique frames a second | 118.4 fps | 3.05 | 113.6 | 119.3 | 9.14 |
| `pace240.sync.lagDriftMsPerMin` Audio lag drift | 12.34 ms/min | 7.55 | 4.36 | 19.46 | 22.66 |
| `pace240.sync.lagLastMs` Audio lag at the last click | -8.64 ms | 1.10 | -10.34 | -8.27 | 6.00 |
| `pace240.sync.lagMeanMs` Audio lag, mean | -12.12 ms | 1.82 | -13.58 | -9.97 | 5.45 |
| `pace240.sync.lagSdMs` Audio lag, spread | 1.96 ms | 0.5803 | 1.41 | 2.57 | 2.00 |
