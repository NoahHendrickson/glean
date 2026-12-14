#!/usr/bin/env python3
"""Reverie's save sounds: a soft mallet on a wooden bar (a marimba).

Writes clip-saved.wav, recording-saved.wav and clip-failed.wav: 48 kHz,
16-bit, stereo, with triangular dither. The app embeds these files as they
are (src/chime.rs). The output is deterministic, so running this again
gives the same bytes:

    python3 assets/chimes/make_chimes.py          # rewrite the files here
    python3 assets/chimes/make_chimes.py OUT_DIR  # write them to OUT_DIR

Python 3, standard library only.

The recipe
  Each note: fundamental (5 ms rise, 0.17 s decay) plus the bar's 4th-ish
  partial (x3.98, -16 dB, gone in 30 ms) and a tiny low "tok" of filtered
  noise (4 ms). Small dry room (RT60 0.35 s, room about -14 dB under the
  notes), fed from the mono sum after a 12 ms pre-delay, with slightly
  different delays left and right. Notes are panned a little with
  constant-power panning.
  clip saved      A4 then D5, 75 ms apart, rising a fourth.
  recording saved D4, A4, D5, 75 ms apart: the clip gesture with a low note
                  in front, a fuller three-step rise.
  clip failed     F4 then D4, 120 ms apart, falling a minor third, softer
                  mallet.
  Each file ends with a raised-cosine fade to exactly zero and is scaled so
  its highest sample sits at `peak` dBFS, chosen so the clip and recording
  sounds measure about -30.8 LUFS (max momentary, K-weighted) and the
  failure sound 0.7 dB under that. The first and last frames are zero.

These sounds were chosen by ear from candidates on the repository's
design/chime-candidates branch (chime-candidates/round3, the g-marimba
family), where the measurements of each file are kept.
"""

import math
import os
import struct
import sys

SR = 48000

SEMITONES_FROM_A4 = {"D4": -7, "F4": -4, "A4": 0, "D5": 5}

ROOM = {"rt60": 0.35, "wet_db": -13.0, "damp": 0.35, "size": 0.55}

SOUNDS = {
    # notes: (start s, note, velocity 0..1, pan -1..1)
    "clip-saved": {"len": 0.70, "fade": 0.18, "peak": -21.2,
                   "notes": [(0.000, "A4", 0.85, -0.15),
                             (0.075, "D5", 1.00, 0.15)]},
    "recording-saved": {"len": 0.85, "fade": 0.22, "peak": -20.8,
                        "notes": [(0.000, "D4", 0.75, -0.25),
                                  (0.075, "A4", 0.85, 0.0),
                                  (0.150, "D5", 1.00, 0.25)]},
    "clip-failed": {"len": 0.80, "fade": 0.22, "peak": -23.7,
                    "soft": True,
                    "notes": [(0.000, "F4", 0.90, 0.10),
                              (0.120, "D4", 1.00, -0.10)]},
}


def hz(note):
    """Equal temperament, A4 = 440 Hz."""
    return 440.0 * 2 ** (SEMITONES_FROM_A4[note] / 12)


def rise(t, attack):
    """Raised-cosine rise from 0 to 1 over `attack` seconds."""
    if t <= 0.0:
        return 0.0
    if t >= attack:
        return 1.0
    return 0.5 - 0.5 * math.cos(math.pi * t / attack)


def env(t, attack, tau):
    """Raised-cosine rise, then exponential decay with time constant tau."""
    if t <= 0.0:
        return 0.0
    return rise(t, attack) * math.exp(-max(0.0, t - attack) / tau)


class Noise:
    """32-bit LCG noise in [-1, 1)."""

    def __init__(self, seed):
        self.state = seed & 0xFFFFFFFF

    def next(self):
        self.state = (self.state * 1664525 + 1013904223) & 0xFFFFFFFF
        return self.state / 2147483648.0 - 1.0


def marimba(f, vel, n, soft):
    out = [0.0] * n
    tw = 2.0 * math.pi
    hi = 0.10 if soft else 0.16          # upper partial level (about -16 dB)
    tok = 0.06 if soft else 0.09         # mallet noise level
    noise = Noise(int(f * 1000))
    lp1 = lp2 = 0.0
    a = 1.0 - math.exp(-tw * 700.0 / SR)  # one-pole low-pass at 700 Hz, twice
    for i in range(n):
        t = i / SR
        s = env(t, 0.005, 0.17) * math.sin(tw * f * t)
        s += hi * env(t, 0.003, 0.030) * math.sin(tw * 3.98 * f * t)
        lp1 += a * (noise.next() - lp1)
        lp2 += a * (lp1 - lp2)
        s += tok * env(t, 0.001, 0.004) * lp2 * 4.0
        out[i] = vel * s
    return out


class Comb:
    def __init__(self, delay, g, damp):
        self.buf = [0.0] * delay
        self.i = 0
        self.g = g
        self.damp = damp
        self.lp = 0.0

    def tick(self, x):
        y = self.buf[self.i]
        self.lp = y * (1.0 - self.damp) + self.lp * self.damp
        self.buf[self.i] = x + self.g * self.lp
        self.i = (self.i + 1) % len(self.buf)
        return y


class AllPass:
    def __init__(self, delay, g=0.5):
        self.buf = [0.0] * delay
        self.i = 0
        self.g = g

    def tick(self, x):
        b = self.buf[self.i]
        y = b - self.g * x
        self.buf[self.i] = x + self.g * b
        self.i = (self.i + 1) % len(self.buf)
        return y


COMB_MS = [25.3, 26.9, 29.0, 30.7]       # Schroeder-style spread of delays
ALLPASS_MS = [5.0, 1.7]
SPREAD_MS = 0.48                         # right side is this much longer


def room(mono, rt60, damp, size):
    """Small stereo room: 4 damped combs + 2 all-passes per side."""
    sides = []
    for extra in (0.0, SPREAD_MS):
        combs = []
        for ms in COMB_MS:
            d = int(round((ms * size + extra) * SR / 1000.0))
            g = 10.0 ** (-3.0 * d / (rt60 * SR))
            combs.append(Comb(d, g, damp))
        aps = [AllPass(int(round((ms * size + extra) * SR / 1000.0)))
               for ms in ALLPASS_MS]
        side = []
        for x in mono:
            y = sum(c.tick(x) for c in combs) * 0.25
            for ap in aps:
                y = ap.tick(y)
            side.append(y)
        sides.append(side)
    return sides


def render(spec):
    n = int(round(spec["len"] * SR))
    left = [0.0] * n
    right = [0.0] * n
    for start, note, vel, pan in spec["notes"]:
        s0 = int(round(start * SR))
        tone = marimba(hz(note), vel, n - s0, spec.get("soft", False))
        angle = (pan + 1.0) * math.pi / 4.0
        gl, gr = math.cos(angle), math.sin(angle)
        for i, v in enumerate(tone):
            left[s0 + i] += gl * v
            right[s0 + i] += gr * v
    pre = int(0.012 * SR)                # 12 ms pre-delay into the room
    feed = [0.0] * pre + [(l + r) * 0.5 for l, r in zip(left, right)][:n - pre]
    wl, wr = room(feed, ROOM["rt60"], ROOM["damp"], ROOM["size"])
    wet = 10.0 ** (ROOM["wet_db"] / 20.0)
    for i in range(n):
        left[i] += wet * wl[i]
        right[i] += wet * wr[i]
    # Raised-cosine fade to exactly zero on the last sample.
    nf = int(round(spec["fade"] * SR))
    for j in range(nf):
        g = 0.5 - 0.5 * math.cos(math.pi * j / (nf - 1))  # 0 at the end
        left[n - 1 - j] *= g
        right[n - 1 - j] *= g
    left[0] = right[0] = 0.0
    peak = max(max(abs(v) for v in left), max(abs(v) for v in right))
    scale = 10.0 ** (spec["peak"] / 20.0) / peak
    return [v * scale for v in left], [v * scale for v in right]


def quantize(left, right):
    """16-bit with TPDF dither (+-1 LSB), dither faded out at both ends so
    the first and last samples are exactly zero."""
    noise = Noise(0x5EED)
    n = len(left)
    ramp = 480                           # 10 ms
    frames = bytearray()
    for i in range(n):
        dg = min(1.0, i / ramp, (n - 1 - i) / ramp)
        pair = []
        for x in (left[i], right[i]):
            d = 0.5 * (noise.next() + noise.next()) * dg   # triangular
            q = int(math.floor(x * 32767.0 + d + 0.5))
            pair.append(max(-32768, min(32767, q)))
        frames += struct.pack("<hh", *pair)
    return bytes(frames)


def write_wav(path, frames, channels=2):
    """A canonical 44-byte header: RIFF, a 16-byte PCM fmt chunk, data."""
    with open(path, "wb") as fh:
        fh.write(b"RIFF" + struct.pack("<I", 36 + len(frames)) + b"WAVE")
        fh.write(b"fmt " + struct.pack("<IHHIIHH", 16, 1, channels, SR,
                                       SR * channels * 2, channels * 2, 16))
        fh.write(b"data" + struct.pack("<I", len(frames)) + frames)


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(os.path.abspath(__file__))
    for name, spec in SOUNDS.items():
        path = os.path.join(out, name + ".wav")
        write_wav(path, quantize(*render(spec)))
        print("wrote", path)


if __name__ == "__main__":
    main()
