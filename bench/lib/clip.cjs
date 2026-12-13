'use strict';
// Reading a recorded clip: its streams, each frame's timestamp and marker
// strip, and its first audio track. And reading the player's own log of
// what it presented and when.

const fs = require('node:fs');
const path = require('node:path');
const scene = require('./scene.cjs');
const { run, threads } = require('./tools.cjs');

async function probe(file) {
    const { stdout } = await run('ffprobe', ['-v', 'error', '-show_format', '-show_streams', '-of', 'json', file]);
    const info = JSON.parse(stdout.toString());
    const streams = info.streams || [];
    const video = streams.find(stream => stream.codec_type === 'video');
    if (!video) throw new Error(`${file} has no video stream`);
    const [num, den] = String(video.r_frame_rate || '0/1').split('/').map(Number);
    return {
        sizeBytes: Number(info.format.size),
        durationS: Number(info.format.duration),
        video: {
            codec: video.codec_name, width: video.width, height: video.height, fps: num / (den || 1),
            frames: Number(video.nb_frames), durationS: Number(video.duration), startS: Number(video.start_time),
            pixelFormat: video.pix_fmt, colorSpace: video.color_space || null, colorRange: video.color_range || null,
        },
        audio: streams.filter(stream => stream.codec_type === 'audio').map(stream => ({
            codec: stream.codec_name, sampleRate: Number(stream.sample_rate), channels: stream.channels,
            durationS: Number(stream.duration), startS: Number(stream.start_time),
            name: (stream.tags && (stream.tags.handler_name || stream.tags.title)) || null,
        })),
    };
}

// Presentation timestamps (seconds, ascending) and sizes in bytes of the
// frames a player shows, and the size of the whole video stream.
async function videoTiming(file) {
    const { stdout } = await run('ffprobe', ['-v', 'error', '-select_streams', 'v:0', '-show_entries',
        'packet=pts_time,size,flags', '-of', 'csv=p=0', file]);
    const shown = [];
    let bytes = 0;
    let keyframes = 0;
    for (const line of stdout.toString().split(/\r?\n/)) {
        if (!line.trim()) continue;
        const [time, size, flags = ''] = line.split(',');
        bytes += Number(size);
        if (flags.includes('D')) continue; // decoded but never shown
        if (flags.includes('K')) keyframes++;
        shown.push({ pts: Number(time), size: Number(size) });
    }
    shown.sort((a, b) => a.pts - b.pts);
    return { pts: shown.map(packet => packet.pts), sizes: shown.map(packet => packet.size), bytes, keyframes };
}

// One full decode of the file, every stream. Returns one entry per shown
// frame, with its timestamp, its size in the file and what its marker strip
// says (`marker` is null where the strip could not be read), and ffmpeg's
// complaints, which are empty when the file plays cleanly.
async function readFrames(file) {
    const [timing, decoded] = await Promise.all([
        videoTiming(file),
        run('ffmpeg', ['-v', 'error', '-nostdin', '-threads', String(threads()), '-i', file,
            '-map', '0:v:0', '-vf', scene.MARKER_FILTER, '-fps_mode', 'passthrough', '-f', 'rawvideo', 'pipe:1',
            '-map', '0:a?', '-f', 'null', '-'], { allowFailure: true }),
    ]);
    const errors = decoded.code === 0 ? decoded.stderr.trim() : decoded.stderr.trim() || `ffmpeg exited with ${decoded.code}`;
    const size = scene.MARK_COLS * scene.MARK_ROWS;
    const count = decoded.stdout.length / size;
    if (!Number.isInteger(count) || count !== timing.pts.length) {
        throw new Error(`${file}: decoded ${count} frames but the file lists ${timing.pts.length} shown packets. ${errors.slice(0, 300)}`);
    }
    const frames = timing.pts.map((pts, index) => ({ index, pts, size: timing.sizes[index], marker: scene.decodeMarkers(decoded.stdout, index * size) }));
    return { frames, bytes: timing.bytes, keyframes: timing.keyframes, errors };
}

// The first audio track as mono 48 kHz samples on the file's own timeline:
// sample 0 is time 0, whatever the track's start offset.
async function readAudio(file, track = 0) {
    const { stdout } = await run('ffmpeg', ['-v', 'error', '-nostdin', '-i', file, '-map', `0:a:${track}`,
        '-af', 'aresample=async=1:first_pts=0', '-ac', '1', '-ar', '48000', '-f', 's16le', 'pipe:1']);
    return new Int16Array(stdout.buffer, stdout.byteOffset, stdout.length >> 1);
}

// frames.bin, as the source writes it: one record per present, holding its
// number (u32), the scene frame it showed (u32), when it returned (i64,
// performance-counter ticks) and the audio clock in ms (i32).
const FRAME_BYTES = 20;

// The same records from [{ counter, sceneIndex, qpc, audioMs }], `qpc` a BigInt.
function packFrames(records) {
    const raw = Buffer.alloc(records.length * FRAME_BYTES);
    records.forEach((record, i) => {
        raw.writeUInt32LE(record.counter, i * FRAME_BYTES);
        raw.writeUInt32LE(record.sceneIndex, i * FRAME_BYTES + 4);
        raw.writeBigInt64LE(record.qpc, i * FRAME_BYTES + 8);
        raw.writeInt32LE(record.audioMs, i * FRAME_BYTES + 16);
    });
    return raw;
}

// The player's log: when each present returned (seconds since it started),
// which scene frame it showed, and the events it fired.
function readPlayer(dir) {
    const info = JSON.parse(fs.readFileSync(path.join(dir, 'player.json'), 'utf8'));
    const raw = fs.readFileSync(path.join(dir, 'frames.bin'));
    const count = raw.length / FRAME_BYTES;
    const start = BigInt(info.startQpc);
    const frequency = info.qpcFrequency;
    const time = new Float64Array(count);
    const sceneIndex = new Uint16Array(count);
    const audioMs = new Int32Array(count);
    for (let i = 0; i < count; i++) {
        sceneIndex[i] = raw.readUInt32LE(i * FRAME_BYTES + 4);
        time[i] = Number(raw.readBigInt64LE(i * FRAME_BYTES + 8) - start) / frequency;
        audioMs[i] = raw.readInt32LE(i * FRAME_BYTES + 16);
    }
    const events = {};
    for (const event of info.events) {
        events[event.name] = { ...event, time: Number(BigInt(event.qpc) - start) / frequency };
    }
    return { info, count, time, sceneIndex, audioMs, events, utcMs: seconds => info.startUtcMs + seconds * 1000 };
}

module.exports = { probe, videoTiming, readFrames, readAudio, readPlayer, packFrames };
