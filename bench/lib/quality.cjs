'use strict';
// Picture quality against the exact reference.
//
// Each recorded frame's marker names the scene frame it shows. The
// reference for that frame is rebuilt bit for bit, converted to the standard
// reference format (8-bit 4:2:0, BT.709, limited range) and compared: VMAF, PSNR
// and SSIM over the whole picture, PSNR and SSIM over each region of
// interest. The marker strip is cropped away on both sides.
//
// The window scored is one scene loop long, so every run scores the same
// content wherever its clip happens to start: the whole easy stretch and
// the whole hard one. Each stretch is also scored on its own.

const fs = require('node:fs');
const path = require('node:path');
const matrix = require('./matrix.cjs');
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

// Static text under this is covered, not badly encoded: clean clips score
// 45 dB or more.
const COVERED_DB = 35;

// Leave the same corner out of every frame of every clip, up to the
// fine detail region. Subtract squared errors in proportion to pixel count.
const [left, bottom] = scene.ROI.detail;
const corner = [left, scene.STRIP, scene.WIDTH - left, bottom - scene.STRIP];
function withoutCorner(whole, errors) {
    const area = scene.CONTENT[2] * scene.CONTENT[3];
    const omitted = corner[2] * corner[3];
    return whole.map((value, i) => Math.max(0, (value * area - errors[i] * omitted) / (area - omitted)));
}

// Scores frames [from, to) of `clip`. `frames` is readFrames' list for the
// whole clip. Scratch files go to `workDir`.
async function score(clip, frames, sceneData, workDir, { from, to, fps = 120, tagged = null }) {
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

    const window = frames.slice(from, to);
    const samples = matrix.samples(window);
    const rois = Object.entries(scene.ROI);
    const frame = Buffer.alloc(scene.WIDTH * scene.HEIGHT * 4);
    // The usual pass also returns a few raw Y planes. Only a measured
    // BT.601 clip needs a second pass, and then only for PSNR.
    const compare = async (standard, prefix) => {
        const graph = [];
        const outputs = [];
        let parts = 0;
        const add = (rect, filter) => {
            const i = parts++;
            graph.push(`[e${i}]${crop(rect)}[ea${i}];[r${i}]${crop(rect)}[ra${i}];[ea${i}][ra${i}]${filter}:shortest=1[o${i}]`);
            outputs.push('-map', `[o${i}]`, '-f', 'null', '-');
        };
        if (!prefix) add(scene.CONTENT, `libvmaf=n_threads=${threads()}:feature=name=psnr|name=float_ssim:log_fmt=json:log_path=vmaf.json`);
        else add(scene.CONTENT, `psnr=stats_file=${prefix}whole.psnr`);
        for (const [name, rect] of rois) {
            add(rect, `psnr=stats_file=${prefix}${name}.psnr`);
            if (!prefix) add(rect, `ssim=stats_file=${name}.ssim`);
        }
        add(corner, `psnr=stats_file=${prefix}corner.psnr`);
        const labels = name => Array.from({ length: parts }, (_, i) => `[${name}${i}]`).join('');
        const sample = !prefix && samples.length > 0;
        if (sample) {
            graph.push(`[sample]select='${samples.map(i => `eq(n,${i})`).join('+')}',extractplanes=y[y]`);
            outputs.push('-map', '[y]', '-fps_mode', 'passthrough', '-f', 'rawvideo', 'pipe:1');
        }
        // Relabel decoded pixels for this pass only. Otherwise ffmpeg can
        // silently convert the BT.601 reference back to the file's tag.
        const label = prefix ? 'setparams=colorspace=bt470bg,' : '';
        graph.unshift(
            `[0:v:0]trim=start_frame=${from}:end_frame=${to},${label}settb=1/${fps},setpts=N,split=${parts + Number(sample)}${labels('e')}${sample ? '[sample]' : ''}`,
            `[1:v]scale=out_color_matrix=${standard}:out_range=limited,format=yuv420p,settb=1/${fps},setpts=N,split=${parts}${labels('r')}`,
        );
        return run('ffmpeg', ['-v', 'error', '-nostdin', '-threads', String(threads()), '-i', path.resolve(clip),
            '-f', 'rawvideo', '-pixel_format', 'bgra', '-video_size', `${scene.WIDTH}x${scene.HEIGHT}`, '-framerate', String(fps), '-i', 'pipe:0',
            '-filter_complex', graph.join(';'), ...outputs], {
            cwd: workDir,
            input: async stdin => {
                for (const index of indices) await write(stdin, scene.composeFrame(sceneData, index, frame));
            },
        });
    };
    const { stdout } = await compare('bt709', '');
    const color = matrix.fit(stdout, samples, indices, sceneData, tagged);
    const errors = name => {
        const values = parseStats(path.join(workDir, `${name}.psnr`), /mse_y:([\d.]+)/);
        if (values.length !== indices.length) throw new Error(`Incomplete ${name} statistics`);
        return values;
    };
    const log = JSON.parse(fs.readFileSync(path.join(workDir, 'vmaf.json'), 'utf8'));
    if (log.frames.length !== indices.length) throw new Error(`VMAF scored ${log.frames.length} of ${indices.length} frames`);
    // Per frame: VMAF, the whole picture's squared error and SSIM, and
    // each region's.
    const vmaf = log.frames.map(entry => entry.metrics.vmaf);
    const mse = log.frames.map(entry => (255 * 255) / 10 ** (entry.metrics.psnr_y / 10));
    const ssim = log.frames.map(entry => entry.metrics.float_ssim);
    const regions = {};
    for (const [name] of rois) {
        const ssimY = parseStats(path.join(workDir, `${name}.ssim`), /Y:([\d.]+)/);
        if (ssimY.length !== indices.length) throw new Error(`Incomplete ${name} statistics`);
        regions[name] = { mse: errors(name), ssim: ssimY };
    }
    const outside = withoutCorner(mse, errors('corner'));
    const extra = { psnrYNoCorner: outside };
    if (color.measured === 'bt601') {
        await compare('bt601', 'matched-');
        extra.psnrYMatched = errors('matched-whole');
        extra.psnrYMatchedNoCorner = withoutCorner(extra.psnrYMatched, errors('matched-corner'));
        for (const [name] of rois) extra[`${name}PsnrYMatched`] = errors(`matched-${name}`);
    }
    // PSNR from the mean squared error over all frames, not the mean of
    // per-frame decibels, which a few perfect frames would inflate.
    const psnr = error => (error > 0 ? 10 * Math.log10((255 * 255) / error) : 100);
    // And at least 6 dB worse than the rest of the picture.
    const covered = regions.hud.mse.map((error, i) => psnr(error) < COVERED_DB && error > 4 * outside[i]);
    const coveredRanges = [];
    for (let i = 0; i < covered.length; i++) {
        if (!covered[i]) continue;
        const first = i;
        while (covered[i + 1]) i++;
        // Ignore short bursts of compression error on sharp text.
        if (i - first + 1 < fps / 20) {
            covered.fill(false, first, i + 1);
            continue;
        }
        const start = window[first].pts;
        const end = frames[from + i + 1]?.pts ?? window[i].pts + 1 / fps;
        coveredRanges.push([round(start), round(end)]);
    }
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
        for (const [key, values] of Object.entries(extra)) summary[key] = round(psnr(mean(of(values))), 3);
        summary.coveredFrames = of(covered).filter(Boolean).length;
        return summary;
    };
    const result = { ...summarize(indices.map(() => true)), guessedFrames: guessed, matrix: color, coveredRanges, stretches: {} };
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

module.exports = { score, window, COVERED_DB };
