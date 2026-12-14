'use strict';
// Picture quality against the exact reference.
//
// Each recorded frame's marker names the scene frame it shows. The
// reference for that frame is rebuilt bit for bit, converted to the clip's
// own format (8-bit 4:2:0, BT.709, limited range) and compared: VMAF, PSNR
// and SSIM over the whole picture, PSNR and SSIM over each region of
// interest. The marker strip is cropped away on both sides.
//
// The window scored is one scene loop long, so every run scores the same
// content wherever its clip happens to start: the whole easy stretch and
// the whole hard one. Each stretch is also scored on its own.

const fs = require('node:fs');
const path = require('node:path');
const scene = require('./scene.cjs');
const { run, write, threads, mean, percentile, round } = require('./tools.cjs');

const crop = ([x, y, w, h]) => `crop=${w}:${h}:${x}:${y}`;

function parseStats(file, pattern) {
    const values = [];
    for (const line of fs.readFileSync(file, 'utf8').split(/\r?\n/)) {
        const match = pattern.exec(line);
        if (match) values.push(Number(match[1]));
    }
    return values;
}

// Scores frames [from, to) of `clip`. `frames` is readFrames' list for the
// whole clip. Scratch files go to `workDir`.
async function score(clip, frames, sceneData, workDir, { from, to, fps = 120 }) {
    fs.mkdirSync(workDir, { recursive: true });
    // The scene frame behind each recorded frame. An unreadable marker
    // takes its neighbour's, so one bad strip can't shift the comparison.
    const indices = [];
    let guessed = 0;
    for (let i = from; i < to; i++) {
        if (frames[i].marker) {
            indices.push(frames[i].marker.sceneIndex);
            continue;
        }
        guessed++;
        const near = frames.slice(Math.max(0, i - 4), i + 5).find(frame => frame.marker);
        if (!near) throw new Error(`No readable marker near frame ${i} of ${clip}`);
        indices.push(near.marker.sceneIndex);
    }

    const rois = Object.entries(scene.ROI);
    const parts = 1 + rois.length * 2;
    const labels = prefix => Array.from({ length: parts }, (_, i) => `[${prefix}${i}]`).join('');
    const graph = [
        `[0:v:0]trim=start_frame=${from}:end_frame=${to},settb=1/${fps},setpts=N,split=${parts}${labels('e')}`,
        `[1:v]scale=out_color_matrix=bt709:out_range=limited,format=yuv420p,settb=1/${fps},setpts=N,split=${parts}${labels('r')}`,
        `[e0]${crop(scene.CONTENT)}[ec];[r0]${crop(scene.CONTENT)}[rc]`,
        `[ec][rc]libvmaf=n_threads=${threads()}:feature=name=psnr|name=float_ssim:log_fmt=json:log_path=vmaf.json:shortest=1[o0]`,
    ];
    const outputs = ['-map', '[o0]', '-f', 'null', '-'];
    rois.forEach(([name, rect], i) => {
        const a = 1 + i * 2;
        const b = a + 1;
        graph.push(`[e${a}]${crop(rect)}[ea${i}];[r${a}]${crop(rect)}[ra${i}];[ea${i}][ra${i}]psnr=stats_file=${name}.psnr:shortest=1[o${a}]`);
        graph.push(`[e${b}]${crop(rect)}[eb${i}];[r${b}]${crop(rect)}[rb${i}];[eb${i}][rb${i}]ssim=stats_file=${name}.ssim:shortest=1[o${b}]`);
        outputs.push('-map', `[o${a}]`, '-f', 'null', '-', '-map', `[o${b}]`, '-f', 'null', '-');
    });

    const frame = Buffer.alloc(scene.WIDTH * scene.HEIGHT * 4);
    await run('ffmpeg', ['-v', 'error', '-nostdin', '-threads', String(threads()), '-i', path.resolve(clip),
        '-f', 'rawvideo', '-pixel_format', 'bgra', '-video_size', `${scene.WIDTH}x${scene.HEIGHT}`, '-framerate', String(fps), '-i', 'pipe:0',
        '-filter_complex', graph.join(';'), ...outputs], {
        cwd: workDir,
        input: async stdin => {
            for (const index of indices) await write(stdin, scene.composeFrame(sceneData, index, frame));
        },
    });

    const log = JSON.parse(fs.readFileSync(path.join(workDir, 'vmaf.json'), 'utf8'));
    if (log.frames.length !== indices.length) throw new Error(`VMAF scored ${log.frames.length} of ${indices.length} frames`);
    // Per frame: VMAF, the whole picture's squared error and SSIM, and
    // each region's.
    const vmaf = log.frames.map(entry => entry.metrics.vmaf);
    const mse = log.frames.map(entry => (255 * 255) / 10 ** (entry.metrics.psnr_y / 10));
    const ssim = log.frames.map(entry => entry.metrics.float_ssim);
    const regions = {};
    for (const [name] of rois) {
        const mseY = parseStats(path.join(workDir, `${name}.psnr`), /mse_y:([\d.]+)/);
        const ssimY = parseStats(path.join(workDir, `${name}.ssim`), /Y:([\d.]+)/);
        if (mseY.length !== indices.length || ssimY.length !== indices.length) throw new Error(`Incomplete ${name} statistics`);
        regions[name] = { mse: mseY, ssim: ssimY };
    }
    // PSNR from the mean squared error over all frames, not the mean of
    // per-frame decibels, which a few perfect frames would inflate.
    const psnr = error => (error > 0 ? 10 * Math.log10((255 * 255) / error) : 100);
    const summarize = keep => {
        const of = values => values.filter((_, i) => keep[i]);
        const scores = of(vmaf);
        const summary = {
            frames: scores.length,
            vmaf: round(mean(scores), 3),
            vmafP05: round(percentile(scores, 5), 3),
            vmafMin: round(Math.min(...scores), 3),
            psnrY: round(psnr(mean(of(mse))), 3),
            ssim: round(mean(of(ssim)), 5),
        };
        for (const [name, region] of Object.entries(regions)) {
            summary[`${name}PsnrY`] = round(psnr(mean(of(region.mse))), 3);
            summary[`${name}Ssim`] = round(mean(of(region.ssim)), 5);
        }
        return summary;
    };
    const result = { ...summarize(indices.map(() => true)), guessedFrames: guessed, stretches: {} };
    for (const name of scene.STRETCHES) {
        const keep = indices.map(index => scene.stretchOf(index) === name);
        // Under half a second of a stretch is too little to score.
        if (keep.filter(Boolean).length >= fps / 2) result.stretches[name] = summarize(keep);
    }
    return result;
}

// The window to score: one scene loop, ending half a second before the
// clip does, or as much as the clip has.
function window(frames, fps = 120) {
    const length = Math.round((scene.LOOP / 240) * fps);
    const to = Math.max(0, frames.length - Math.round(fps / 2));
    const from = Math.max(0, to - length);
    return { from, to, fps };
}

module.exports = { score, window };
