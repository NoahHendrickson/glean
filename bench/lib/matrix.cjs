'use strict';
// Fit Y = black + rR + gG + bB to the decoded luma, independent of
// the file's tag and of any picture score.

const scene = require('./scene.cjs');
const { round, sum } = require('./tools.cjs');

const WEIGHTS = { bt709: [0.2126, 0.7152, 0.0722], bt601: [0.299, 0.587, 0.114] };

// Up to five evenly spaced readable frames, relative to the scored window.
function samples(frames) {
    const readable = frames.map((frame, i) => frame.marker ? i : -1).filter(i => i >= 0);
    const count = Math.min(5, readable.length);
    return Array.from({ length: count }, (_, i) => readable[Math.floor((i + 0.5) * readable.length / count)]);
}

function fit(luma, samples, indices, sceneData, tagged) {
    const result = { tagged, measured: 'unclear', weights: null };
    const pixels = scene.WIDTH * scene.HEIGHT;
    if (!samples.length || luma.length !== samples.length * pixels) return result;
    const frame = Buffer.alloc(pixels * 4);
    const rows = Array.from({ length: 4 }, () => new Float64Array(5));
    for (const [n, i] of samples.entries()) {
        scene.composeFrame(sceneData, indices[i], frame);
        // Stay away from corners and the marker strip. Neutral pixels
        // pin down black and gain, saturated ones separate the channels.
        for (let y = 270; y < scene.HEIGHT - 270; y += 11) {
            for (let x = 200; x < scene.WIDTH - 200; x += 11) {
                const p = y * scene.WIDTH + x;
                const r = frame[p * 4 + 2], g = frame[p * 4 + 1], b = frame[p * 4];
                const spread = Math.max(r, g, b) - Math.min(r, g, b);
                if (spread > 15 && spread < 60) continue;
                const v = [1, r, g, b, luma[n * pixels + p]];
                for (let j = 0; j < 4; j++) {
                    for (let k = 0; k < 5; k++) rows[j][k] += v[j] * v[k];
                }
            }
        }
    }
    // Solve the four least-squares equations. No colour variation means
    // there is no matrix to identify.
    for (const [j, row] of rows.entries()) {
        const pivot = row[j];
        if (pivot < 1e-6) return result;
        for (let k = j; k < 5; k++) row[k] /= pivot;
        for (const other of rows) {
            if (other === row) continue;
            const factor = other[j];
            for (let k = j; k < 5; k++) other[k] -= factor * row[k];
        }
    }
    const rgb = rows.slice(1).map(row => row[4]);
    const gain = sum(rgb);
    if (gain < 0.5) return result;
    const weights = rgb.map(value => value / gain);
    result.weights = weights.map(value => round(value, 4));
    for (const [name, expected] of Object.entries(WEIGHTS)) {
        if (weights.every((value, i) => Math.abs(value - expected[i]) < 0.025)) result.measured = name;
    }
    return result;
}

module.exports = { samples, fit };
