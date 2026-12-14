'use strict';
// The benchmark's picture: a deterministic, game-free scene every run shows.
//
// Everything is integer arithmetic on fixed seeds, so the same bytes come
// out on any machine (checked against SCENE_SHA256). The player blits
// rectangles from these textures with CopySubresourceRegion, which copies
// bits, so each displayed frame is known exactly and `composeFrame`
// rebuilds it on the CPU as the reference for VMAF, PSNR and SSIM.
//
// Layout of a 2560x1440 frame:
//   y 0..47      marker strip: 64x2 blocks carrying the present counter,
//                the scene index and the audio clock (see `encodeMarkers`)
//   the rest     a detailed "world", with
//                - six opaque sprites crossing the upper left,
//                - a static HUD panel of sharp text (top right),
//                - a dark panel of faint shadow detail (bottom right),
//                - a panel of grain (bottom left).
// The regions of interest in `ROI` never overlap a sprite or a burst, so
// each isolates one kind of content.
//
// One loop is two stretches of eight seconds, so that a recorder which
// spends bits by need (variable bit rate) can be told from one that spends
// the same everywhere:
//   easy   the world drifts a few pixels a second, the sprites amble and
//          the grain stands still: little changes from frame to frame.
//   hard   the world sweeps at up to 3200 pixels a second, the sprites
//          race, the grain is new every frame and two "bursts" show a
//          different patch of noise every frame, which no encoder can
//          predict from the frame before.
// Hard means hard to encode. Every frame is the same dozen copies for the
// GPU, in either stretch.

const { createHash } = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const WIDTH = 2560;
const HEIGHT = 1440;
const STRIP = 48;
const LOOP = 3840; // scene frames in one loop: 16 s at 240 scene frames a second
const STRETCH = LOOP / 2; // the easy stretch, then the hard one
const STRETCHES = ['easy', 'hard'];
const stretchOf = sceneIndex => STRETCHES[Math.floor((sceneIndex % LOOP) / STRETCH)];
const OPS = 12;
const OP_INTS = 7; // texture, srcX, srcY, width, height, dstX, dstY
const MAGIC = 'GLBS0001';

const MARK_COLS = 64;
const MARK_ROWS = 2;
const MARK_W = WIDTH / MARK_COLS; // 40
const MARK_H = STRIP / MARK_ROWS; // 24

// Screen rectangles scored on their own (x, y, w, h), all even.
const ROI = {
    detail: [1520, 260, 960, 540],
    dark: [1560, 860, 960, 540],
    grain: [40, 1130, 480, 270],
    hud: [1880, 88, 640, 112],
};
const CONTENT = [0, STRIP, WIDTH, HEIGHT - STRIP];

// Pinned once the generator settled. A mismatch means the generator or the
// JavaScript engine changed the picture, and old results no longer compare.
const SCENE_SHA256 = 'f4b09a7fba3cab3da4ee836f6257c9363afa488c7cf97931a678384b4c3d7890';

function hash32(x, y, seed) {
    let h = Math.imul(x, 0x27d4eb2d) ^ Math.imul(y, 0x165667b1) ^ Math.imul(seed, 0x9e3779b1);
    h ^= h >>> 15;
    h = Math.imul(h, 0x85ebca6b);
    h ^= h >>> 13;
    h = Math.imul(h, 0xc2b2ae35);
    h ^= h >>> 16;
    return h >>> 0;
}

// Smooth value noise, 0..255, on a lattice of `1 << shift` pixels.
function valueNoise(width, height, shift, seed) {
    const cell = 1 << shift;
    const out = new Uint8Array(width * height);
    const weight = new Int32Array(cell);
    for (let i = 0; i < cell; i++) {
        const f = Math.floor((i * 256) / cell);
        weight[i] = (f * f * (768 - 2 * f)) >> 16; // smoothstep, 0..256
    }
    const cols = (width >> shift) + 2;
    let upper = new Uint8Array(cols);
    let lower = new Uint8Array(cols);
    const fill = (row, iy) => {
        for (let ix = 0; ix < cols; ix++) row[ix] = hash32(ix, iy, seed) & 255;
    };
    fill(upper, 0);
    fill(lower, 1);
    for (let y = 0; y < height; y++) {
        const iy = y >> shift;
        if (y > 0 && (y & (cell - 1)) === 0) {
            const swap = upper;
            upper = lower;
            lower = swap;
            fill(lower, iy + 1);
        }
        const wy = weight[y & (cell - 1)];
        for (let x = 0; x < width; x++) {
            const ix = x >> shift;
            const wx = weight[x & (cell - 1)];
            const top = upper[ix] * (256 - wx) + upper[ix + 1] * wx;
            const bottom = lower[ix] * (256 - wx) + lower[ix + 1] * wx;
            out[y * width + x] = (top * (256 - wy) + bottom * wy) >> 16;
        }
    }
    return out;
}

const FONT = {
    A: '01110100011000111111100011000110001', B: '11110100011000111110100011000111110',
    C: '01110100011000010000100001000101110', D: '11110100011000110001100011000111110',
    E: '11111100001000011110100001000011111', F: '11111100001000011110100001000010000',
    G: '01110100011000010111100011000101111', H: '10001100011000111111100011000110001',
    I: '01110001000010000100001000010001110', J: '00111000100001000010000101001001100',
    K: '10001100101010011000101001001010001', L: '10000100001000010000100001000011111',
    M: '10001110111010110101100011000110001', N: '10001110011010110011100011000110001',
    O: '01110100011000110001100011000101110', P: '11110100011000111110100001000010000',
    Q: '01110100011000110001101011001001101', R: '11110100011000111110101001001010001',
    S: '01111100001000001110000010000111110', T: '11111001000010000100001000010000100',
    U: '10001100011000110001100011000101110', V: '10001100011000110001100010101000100',
    W: '10001100011000110101101011010101010', X: '10001100010101000100010101000110001',
    Y: '10001100010101000100001000010000100', Z: '11111000010001000100010001000011111',
    0: '01110100011001110101110011000101110', 1: '00100011000010000100001000010001110',
    2: '01110100010000100010001000100011111', 3: '11111000100010000010000011000101110',
    4: '00010001100101010010111110001000010', 5: '11111100001111000001000011000101110',
    6: '00110010001000011110100011000101110', 7: '11111000010001000100010000100001000',
    8: '01110100011000101110100011000101110', 9: '01110100011000101111000010001001100',
    '.': '00000000000000000000000000110001100', '-': '00000000000000011111000000000000000',
    '/': '00001000010001000100010001000010000', ':': '00000011000110000000011000110000000',
    ' ': '00000000000000000000000000000000000',
};

// Draws 5x7 text at an integer scale. `put(x, y)` sets one pixel.
function drawText(text, x, y, scale, put) {
    let cursor = x;
    for (const ch of text) {
        const glyph = FONT[ch] || FONT[' '];
        for (let row = 0; row < 7; row++) {
            for (let col = 0; col < 5; col++) {
                if (glyph[row * 5 + col] !== '1') continue;
                for (let sy = 0; sy < scale; sy++) {
                    for (let sx = 0; sx < scale; sx++) put(cursor + col * scale + sx, y + row * scale + sy);
                }
            }
        }
        cursor += 6 * scale;
    }
}

function texture(width, height) {
    return { width, height, data: Buffer.alloc(width * height * 4, 255) };
}

function setPixel(tex, x, y, r, g, b) {
    if (x < 0 || y < 0 || x >= tex.width || y >= tex.height) return;
    const o = (y * tex.width + x) * 4;
    tex.data[o] = b;
    tex.data[o + 1] = g;
    tex.data[o + 2] = r;
}

const clamp = value => (value < 0 ? 0 : value > 255 ? 255 : value);

// Terrain colours by height: water, shore, grass, rock, snow.
const RAMP = [
    [0, 14, 40, 92], [70, 24, 92, 140], [96, 196, 178, 120], [112, 66, 132, 54],
    [160, 44, 96, 40], [192, 112, 98, 84], [226, 150, 148, 150], [255, 244, 246, 250],
];

function ramp(height) {
    for (let i = 1; i < RAMP.length; i++) {
        if (height <= RAMP[i][0]) {
            const a = RAMP[i - 1];
            const b = RAMP[i];
            const t = Math.floor(((height - a[0]) * 256) / (b[0] - a[0]));
            return [1, 2, 3].map(c => (a[c] * (256 - t) + b[c] * t) >> 8);
        }
    }
    return RAMP[RAMP.length - 1].slice(1);
}

function makeWorld(width, height) {
    const tex = texture(width, height);
    const octaves = [[9, 8, 11], [7, 4, 12], [5, 2, 13], [3, 1, 14]].map(([shift, gain, seed]) => ({
        gain, field: valueNoise(width, height, shift, seed),
    }));
    const elevation = new Uint8Array(width * height);
    for (let i = 0; i < elevation.length; i++) {
        let sum = 0;
        for (const octave of octaves) sum += octave.field[i] * octave.gain;
        elevation[i] = Math.floor(sum / 15);
    }
    const biome = valueNoise(width, height, 9, 21);
    const colours = Array.from({ length: 256 }, (_, h) => ramp(h));
    for (let y = 0; y < height; y++) {
        for (let x = 0; x < width; x++) {
            const i = y * width + x;
            const h = elevation[i];
            const left = elevation[x > 0 ? i - 1 : i];
            const right = elevation[x < width - 1 ? i + 1 : i];
            const up = elevation[y > 0 ? i - width : i];
            const down = elevation[y < height - 1 ? i + width : i];
            const slope = (right - left) * 5 + (down - up) * 3;
            const grit = (hash32(x, y, 31) & 31) - 16;
            const zone = biome[i];
            let [r, g, b] = colours[h];
            // Foliage and rock carry per-pixel grit; water stays smooth.
            const rough = h > 100 ? grit : grit >> 2;
            let light = 256 + slope * 6 + rough * 3;
            if (((h * 4) & 31) === 0 && h > 100) light -= 70; // contour lines, one pixel wide
            if ((x & 255) === 0 || (y & 255) === 0) light -= 40; // survey grid
            if (zone < 84) light = (light * (40 + zone)) >> 8; // caves: deep shadow
            else if (zone > 176) light += (zone - 176) * 2; // sunlit ground
            r = clamp((r * light) >> 8);
            g = clamp((g * light) >> 8);
            b = clamp((b * light) >> 8);
            const o = i * 4;
            tex.data[o] = b;
            tex.data[o + 1] = g;
            tex.data[o + 2] = r;
        }
    }
    // Map labels: small sharp text that moves with the terrain.
    for (let ty = 0; ty * 256 + 40 < height; ty++) {
        for (let tx = 0; tx * 512 + 40 < width; tx++) {
            const label = `SECTOR ${String(tx).padStart(2, '0')}-${String(ty).padStart(2, '0')}`;
            const bright = (tx + ty) & 1;
            drawText(label, tx * 512 + 24, ty * 256 + 24, 2, (x, y) => {
                if (bright) setPixel(tex, x, y, 250, 250, 240);
                else setPixel(tex, x, y, 12, 12, 16);
            });
        }
    }
    return tex;
}

function makeDark(width, height) {
    const tex = texture(width, height);
    const fields = [valueNoise(width, height, 6, 41), valueNoise(width, height, 4, 42), valueNoise(width, height, 2, 43)];
    for (let y = 0; y < height; y++) {
        for (let x = 0; x < width; x++) {
            const i = y * width + x;
            const v = (fields[0][i] * 4 + fields[1][i] * 2 + fields[2][i]) / 7;
            let luma = 8 + Math.floor((v * 36) / 256);
            if (((x + y) & 15) < 2) luma += 3; // faint diagonal weave
            luma += (hash32(x, y, 44) & 3) - 1;
            // Three dim lamps.
            for (const [cx, cy, radius] of [[260, 180, 150], [760, 400, 190], [520, 90, 90]]) {
                const d2 = (x - cx) * (x - cx) + (y - cy) * (y - cy);
                if (d2 < radius * radius) luma += Math.floor((26 * (radius * radius - d2)) / (radius * radius));
            }
            setPixel(tex, x, y, clamp(luma - 2), clamp(luma), clamp(luma + 6));
        }
    }
    for (let line = 0; line * 96 + 40 < height; line++) {
        drawText('SHADOW DETAIL 0123456789', 60 + (line & 1) * 240, 40 + line * 96, 3, (x, y) => {
            const o = (y * tex.width + x) * 4;
            if (x < 0 || y < 0 || x >= width || y >= height) return;
            for (let c = 0; c < 3; c++) tex.data[o + c] = clamp(tex.data[o + c] + 9);
        });
    }
    return tex;
}

function makeGrain(tileWidth, tileHeight, tiles) {
    const tex = texture(tileWidth, tileHeight * tiles);
    const base = valueNoise(tileWidth, tileHeight, 4, 51);
    for (let tile = 0; tile < tiles; tile++) {
        for (let y = 0; y < tileHeight; y++) {
            for (let x = 0; x < tileWidth; x++) {
                const noise = hash32(x, y, 60 + tile);
                const v = 70 + ((base[y * tileWidth + x] * 110) >> 8);
                setPixel(tex, x, tile * tileHeight + y,
                    clamp(v + ((noise & 63) - 32)), clamp(v + (((noise >> 8) & 63) - 32)), clamp(v + (((noise >> 16) & 63) - 32)));
            }
        }
    }
    return tex;
}

// Two areas that show a different patch of this noise every frame in the
// hard stretch, like particle effects: left of the regions of interest.
const BURSTS = [[120, 200, 640, 360], [760, 620, 640, 360]];
const BURST_FIELD = [2560, 1024];

function makeBurst(width, height) {
    const tex = texture(width, height);
    const coarse = valueNoise(width, height, 5, 71);
    const fine = valueNoise(width, height, 2, 72);
    for (let y = 0; y < height; y++) {
        for (let x = 0; x < width; x++) {
            const i = y * width + x;
            const noise = hash32(x, y, 73);
            const v = 40 + ((coarse[i] * 90) >> 8) + ((fine[i] * 70) >> 8) + ((noise & 31) - 16);
            // Embers on the left of the field, sparks of ice on the right.
            const warm = x < width / 2;
            setPixel(tex, x, y, clamp(v + (warm ? 50 : -30)), clamp(v + (((noise >> 8) & 15) - 8)), clamp(v + (warm ? -30 : 50)));
        }
    }
    return tex;
}

const SPRITE = 96;
const SPRITE_COLOURS = [[255, 64, 48], [255, 214, 10], [48, 209, 88], [10, 132, 255], [191, 90, 242], [255, 255, 255]];

function makeSprites() {
    const tex = texture(SPRITE * SPRITE_COLOURS.length, SPRITE);
    SPRITE_COLOURS.forEach(([r, g, b], index) => {
        for (let y = 0; y < SPRITE; y++) {
            for (let x = 0; x < SPRITE; x++) {
                const edge = x < 4 || y < 4 || x >= SPRITE - 4 || y >= SPRITE - 4;
                const checker = ((x >> 3) + (y >> 3)) & 1;
                if (edge) setPixel(tex, index * SPRITE + x, y, 0, 0, 0);
                else if (checker) setPixel(tex, index * SPRITE + x, y, r, g, b);
                else setPixel(tex, index * SPRITE + x, y, r >> 2, g >> 2, b >> 2);
            }
        }
        for (let y = 26; y < 70; y++) for (let x = 30; x < 66; x++) setPixel(tex, index * SPRITE + x, y, 16, 16, 20);
        drawText(String(index + 1), index * SPRITE + 36, 30, 5, (x, y) => setPixel(tex, x, y, 255, 255, 255));
    });
    return tex;
}

function makeHud(width, height) {
    const tex = texture(width, height);
    for (let y = 0; y < height; y++) {
        for (let x = 0; x < width; x++) {
            const border = x < 2 || y < 2 || x >= width - 2 || y >= height - 2;
            if (border) setPixel(tex, x, y, 200, 200, 210);
            else setPixel(tex, x, y, 22, 22, 28);
        }
    }
    const white = (x, y) => setPixel(tex, x, y, 240, 240, 240);
    // Still "GLEAN": the scene is pinned by its hash (SCENE_SHA256), and
    // results only compare with baselines taken on the same picture.
    drawText('GLEAN BENCH  SCENE 1  1440P', 16, 12, 3, white);
    drawText('0123456789 ABCDEFGHIJKLMNOPQRSTUVWXYZ', 16, 44, 2, white);
    drawText('THE QUICK BROWN FOX JUMPS OVER THE LAZY DOG 42.08 / 120', 16, 68, 1, (x, y) => setPixel(tex, x, y, 150, 220, 150));
    for (let x = 16; x < width - 16; x += 2) {
        const tall = ((x - 16) % 40) === 0;
        for (let y = tall ? 86 : 94; y < 102; y++) setPixel(tex, x, y, 255, 196, 0);
    }
    return tex;
}

// Position `index` of a stretch on a path of `cycles` whole turns. Whole
// turns and the same phases in both stretches mean nothing jumps where one
// stretch hands over to the other.
const turn = (index, cycles, phase) => (2 * Math.PI * cycles * index) / STRETCH + phase;

function makeOps() {
    const ops = new Int32Array(LOOP * OPS * OP_INTS);
    const set = (frame, slot, values) => ops.set(values, (frame * OPS + slot) * OP_INTS);
    for (let i = 0; i < LOOP; i++) {
        for (let slot = 0; slot < OPS; slot++) set(i, slot, [-1, 0, 0, 0, 0, 0, 0]);
        const hard = i >= STRETCH;
        const j = i % STRETCH;
        const wx = Math.round(512 + (hard ? 512 * Math.sin(turn(j, 8, 0)) : 96 * Math.sin(turn(j, 1, 0))));
        const wy = Math.round(288 + (hard ? 288 * Math.sin(turn(j, 5, 0)) : 48 * Math.sin(turn(j, 2, 0))));
        set(i, 0, [0, wx, wy, WIDTH, HEIGHT - STRIP, 0, STRIP]);
        const dx = Math.round(64 + 64 * Math.sin(turn(j, 1, 0)));
        const dy = Math.round(32 + 32 * Math.cos(turn(j, 1, 0)));
        set(i, 1, [1, dx, dy, ROI.dark[2], ROI.dark[3], ROI.dark[0], ROI.dark[1]]);
        set(i, 2, [2, 0, (hard ? j % 8 : 0) * ROI.grain[3], ROI.grain[2], ROI.grain[3], ROI.grain[0], ROI.grain[1]]);
        if (hard) {
            BURSTS.forEach(([x, y, w, h], n) => {
                const pick = hash32(j, n, 74);
                const half = BURST_FIELD[0] / 2;
                const sx = n * half + (pick % (half - w + 1));
                const sy = (pick >>> 12) % (BURST_FIELD[1] - h + 1);
                set(i, 3 + n, [5, sx, sy, w, h, x, y]);
            });
        }
        for (let s = 0; s < SPRITE_COLOURS.length; s++) {
            const sx = Math.round(660 + 620 * Math.sin(turn(j, hard ? 3 + s : 1, s * 1.1)));
            const sy = Math.round(520 + 420 * Math.sin(turn(j, hard ? 3 + ((s * 2) % 5) : 1, s * 0.7)));
            set(i, 5 + s, [3, s * SPRITE, 0, SPRITE, SPRITE, sx, sy]);
        }
        set(i, 11, [4, 0, 0, ROI.hud[2], ROI.hud[3], ROI.hud[0], ROI.hud[1]]);
    }
    return ops;
}

function generate() {
    const textures = [
        makeWorld(WIDTH + 1024, HEIGHT - STRIP + 576),
        makeDark(ROI.dark[2] + 128, ROI.dark[3] + 64),
        makeGrain(ROI.grain[2], ROI.grain[3], 8),
        makeSprites(),
        makeHud(ROI.hud[2], ROI.hud[3]),
        makeBurst(BURST_FIELD[0], BURST_FIELD[1]),
    ];
    return { width: WIDTH, height: HEIGHT, loop: LOOP, textures, ops: makeOps() };
}

function serialize(scene) {
    const header = Buffer.alloc(8 + 5 * 4);
    header.write(MAGIC, 0, 'latin1');
    [scene.width, scene.height, scene.loop, scene.textures.length, OPS].forEach((v, i) => header.writeUInt32LE(v, 8 + i * 4));
    const parts = [header];
    for (const tex of scene.textures) {
        const size = Buffer.alloc(8);
        size.writeUInt32LE(tex.width, 0);
        size.writeUInt32LE(tex.height, 4);
        parts.push(size, tex.data);
    }
    parts.push(Buffer.from(scene.ops.buffer, scene.ops.byteOffset, scene.ops.byteLength));
    return Buffer.concat(parts);
}

function parse(buffer) {
    if (buffer.toString('latin1', 0, 8) !== MAGIC) throw new Error('Not a benchmark scene file');
    const [width, height, loop, count, ops] = [0, 1, 2, 3, 4].map(i => buffer.readUInt32LE(8 + i * 4));
    if (ops !== OPS) throw new Error('Unexpected scene layout');
    let offset = 28;
    const textures = [];
    for (let i = 0; i < count; i++) {
        const w = buffer.readUInt32LE(offset);
        const h = buffer.readUInt32LE(offset + 4);
        offset += 8;
        textures.push({ width: w, height: h, data: buffer.subarray(offset, offset + w * h * 4) });
        offset += w * h * 4;
    }
    const bytes = loop * OPS * OP_INTS * 4;
    if (offset + bytes !== buffer.length) throw new Error('Truncated scene file');
    const opsArray = new Int32Array(loop * OPS * OP_INTS);
    for (let i = 0; i < opsArray.length; i++) opsArray[i] = buffer.readInt32LE(offset + i * 4);
    return { width, height, loop, textures, ops: opsArray };
}

// Returns the scene and the path of its file, generating it on first use.
function load(cacheDir) {
    fs.mkdirSync(cacheDir, { recursive: true });
    const file = path.join(cacheDir, 'scene.bin');
    let bytes = fs.existsSync(file) ? fs.readFileSync(file) : null;
    let digest = bytes && createHash('sha256').update(bytes).digest('hex');
    if (digest !== SCENE_SHA256) {
        bytes = serialize(generate());
        digest = createHash('sha256').update(bytes).digest('hex');
        if (SCENE_SHA256 !== 'PENDING' && digest !== SCENE_SHA256) {
            throw new Error(`The generated scene is ${digest}, not the pinned ${SCENE_SHA256}. ` +
                'The generator or the JavaScript engine changed the picture; results would not compare with earlier ones.');
        }
        fs.writeFileSync(file, bytes);
    }
    return { scene: parse(bytes), file, sha256: digest };
}

// Paints scene frame `index` into `out` (BGRA, WIDTH x HEIGHT). The marker
// strip is left black; `paintMarkers` fills it.
function composeFrame(scene, index, out) {
    const stride = scene.width * 4;
    out.fill(0, 0, STRIP * stride);
    for (let y = 0; y < STRIP; y++) for (let x = 3; x < stride; x += 4) out[y * stride + x] = 255;
    const base = (index % scene.loop) * OPS * OP_INTS;
    for (let slot = 0; slot < OPS; slot++) {
        const o = base + slot * OP_INTS;
        const tex = scene.textures[scene.ops[o]];
        if (!tex) continue;
        const [sx, sy, w, h, dx, dy] = [1, 2, 3, 4, 5, 6].map(k => scene.ops[o + k]);
        for (let row = 0; row < h; row++) {
            const from = ((sy + row) * tex.width + sx) * 4;
            tex.data.copy(out, (dy + row) * stride + dx * 4, from, from + w * 4);
        }
    }
    return out;
}

function crc16(bytes) {
    let crc = 0xffff;
    for (const byte of bytes) {
        crc ^= byte << 8;
        for (let bit = 0; bit < 8; bit++) crc = crc & 0x8000 ? ((crc << 1) ^ 0x1021) & 0xffff : (crc << 1) & 0xffff;
    }
    return crc;
}

// The 128 marker bits for one frame, as 0/1 bytes (row 0 then row 1).
// Row 0: present counter (24 bits), scene index (12), audio clock in ms
// (24), audio clock valid (1), 3 spare. Row 1: CRC-16 of row 0's 8 bytes,
// then 1,0,1,0,1,0,1,0 as level references, then black.
function encodeMarkers({ counter, sceneIndex, audioMs, audioValid }) {
    const bits = new Uint8Array(MARK_COLS * MARK_ROWS);
    const put = (start, length, value) => {
        for (let i = 0; i < length; i++) bits[start + i] = Math.floor(value / 2 ** i) % 2;
    };
    put(0, 24, counter % 2 ** 24);
    put(24, 12, sceneIndex % 4096);
    put(36, 24, audioValid ? Math.floor(audioMs) % 2 ** 24 : 0);
    bits[60] = audioValid ? 1 : 0;
    const packed = new Uint8Array(8);
    for (let i = 0; i < 64; i++) packed[i >> 3] |= bits[i] << (i & 7);
    put(64, 16, crc16(packed));
    for (let i = 0; i < 8; i++) bits[80 + i] = i % 2 === 0 ? 1 : 0;
    return bits;
}

// Reads one frame's markers from 128 grey bytes (the strip scaled to 64x2).
// Returns null when the checksum or the level references don't hold.
//
// An encoder occasionally gets part of one block wrong (a fast software
// encode reuses the previous frame's pixels there), which leaves that
// block grey instead of black or white. Such blocks are the only ones
// whose bit is in doubt, so when the plain reading fails the checksum,
// the grey blocks are tried both ways and the reading is accepted only if
// exactly one combination passes.
function decodeMarkers(grey, offset = 0) {
    const bits = new Uint8Array(MARK_COLS * MARK_ROWS);
    const doubtful = [];
    for (let i = 0; i < bits.length; i++) {
        const level = grey[offset + i];
        bits[i] = level >= 128 ? 1 : 0;
        if (i < 88 && level > 40 && level < 215) doubtful.push(i);
    }
    const take = (start, length) => {
        let value = 0;
        for (let i = length - 1; i >= 0; i--) value = value * 2 + bits[start + i];
        return value;
    };
    const holds = () => {
        const packed = new Uint8Array(8);
        for (let i = 0; i < 64; i++) packed[i >> 3] |= bits[i] << (i & 7);
        if (take(64, 16) !== crc16(packed)) return false;
        for (let i = 0; i < 8; i++) if (bits[80 + i] !== (i % 2 === 0 ? 1 : 0)) return false;
        return true;
    };
    const fields = () => ({ counter: take(0, 24), sceneIndex: take(24, 12), audioMs: take(36, 24), audioValid: bits[60] === 1 });
    if (holds()) return fields();
    if (doubtful.length === 0 || doubtful.length > 4) return null;
    let found = null;
    for (let mask = 1; mask < 1 << doubtful.length; mask++) {
        doubtful.forEach((index, n) => { if (mask >> n & 1) bits[index] ^= 1; });
        if (holds()) {
            if (found) return null;
            found = fields();
        }
        doubtful.forEach((index, n) => { if (mask >> n & 1) bits[index] ^= 1; });
    }
    return found;
}

function paintMarkers(out, fields) {
    const bits = encodeMarkers(fields);
    const stride = WIDTH * 4;
    for (let i = 0; i < bits.length; i++) {
        const level = bits[i] ? 255 : 0;
        const x0 = (i % MARK_COLS) * MARK_W;
        const y0 = Math.floor(i / MARK_COLS) * MARK_H;
        for (let y = y0; y < y0 + MARK_H; y++) {
            const row = y * stride + x0 * 4;
            for (let x = 0; x < MARK_W; x++) {
                out[row + x * 4] = level;
                out[row + x * 4 + 1] = level;
                out[row + x * 4 + 2] = level;
                out[row + x * 4 + 3] = 255;
            }
        }
    }
    return out;
}

// ffmpeg filter that reduces a decoded frame to its 128 marker bytes.
const MARKER_FILTER = `crop=${WIDTH}:${STRIP}:0:0,scale=${MARK_COLS}:${MARK_ROWS}:flags=area,format=gray`;

module.exports = {
    WIDTH, HEIGHT, STRIP, LOOP, STRETCH, STRETCHES, stretchOf, OPS, OP_INTS, ROI, CONTENT, MARK_COLS, MARK_ROWS, MARKER_FILTER, SCENE_SHA256,
    generate, serialize, parse, load, composeFrame, encodeMarkers, decodeMarkers, paintMarkers, crc16,
};
