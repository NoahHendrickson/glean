// Live dither for the portrait.
//
// The source is the page's own 1-bit portrait (img/portrait.svg, 121 x 199 cells).
// Its exact pixel pattern is kept: ink stays black, and every bare cell takes a
// colour from how lit its area is (dead in deep shadow, loose specks, a blue
// half-light, orange light, an orange and cream checker in the brightest planes).
// The figure has no outline; its edge fades into black.
//
// Motion: a wind blows exactly diagonally, up and to the right, on the grid. Lit
// pixels break off her and step away along it one cell at a time, cooling from
// orange through blue to loose specks before they go out, and the cell they left
// stays dark for a moment. Short dashes ride the same diagonal across her and
// re-roll the dither as they pass. It steps 12.5 times a
// second, so it reads as pixels, not video.
//
// The canvas is wider and taller than the art so the pixels have room to leave.
// Draws into <canvas class="portrait">; window.portraitReady settles once the first
// frame is up (index.html holds the page entrance for it).
(function () {
  var SRC_COLS = 121, SRC_ROWS = 199, PAD_R = 36, PAD_T = 30;
  var canvas = document.querySelector('canvas.portrait');
  if (!canvas) return;
  var COLS = SRC_COLS + PAD_R, ROWS = SRC_ROWS + PAD_T;
  canvas.width = COLS;
  canvas.height = ROWS;
  // style.css sizes the canvas from these, so the art itself stays where it was
  canvas.style.setProperty('--wx', String(COLS / SRC_COLS));
  canvas.style.setProperty('--hy', String(ROWS / SRC_ROWS));
  canvas.style.setProperty('--ty', String(PAD_T / SRC_ROWS));
  var ctx = canvas.getContext('2d');

  // TEMPORARY, remove before the pull request: ?dither=N switches between looks so the
  // owner can compare them on the preview server. 0 is the look at 159ce7f.
  //   half:   the blue half-light (and the blue specks)
  //   blues:  how many of the specks are that blue (the rest: one green, one purple, one cream)
  //   cream:  where the cream checker starts in the light band (0 to 1) and how fast it fills
  //   faceCream: the same pair on the face
  //   rim:    on the face, cream only left of this range across the art (full left of the
  //           first value, none right of the second): the lit left edge keeps its highlight
  //   calm:   how much of the face (0 to 1) is kept clear of the white, green and purple specks
  //   SHADOW, MID, LIGHT: the tone bands
  var LOOKS = {
    0: { half: '#0f4596', blues: 3, cream: [.45, 1.1], faceCream: [.45, 1.1], rim: [1, 2], calm: 0, SHADOW: .3, MID: .45, LIGHT: .6 },
    1: { half: '#3d80de', blues: 6, cream: [.8, .75], faceCream: [.45, 1.1], rim: [.5, .55], calm: 1, SHADOW: .3, MID: .45, LIGHT: .6 },
    2: { half: '#4f8ee6', blues: 6, cream: [.8, .75], faceCream: [.45, 1.1], rim: [.5, .55], calm: 1, SHADOW: .3, MID: .45, LIGHT: .6 },
    3: { half: '#1a50a8', blues: 6, cream: [.8, .75], faceCream: [.45, 1.1], rim: [.5, .55], calm: 1, SHADOW: .3, MID: .45, LIGHT: .6 }
  };
  var look = LOOKS[(/[?&]dither=(\d)/.exec(location.search) || [])[1]] || LOOKS[1];

  // Ramp from shadow to light (null is the page showing through: blue half-light,
  // orange, cream) and the loose specks scattered through the shadows
  var pal = {
    ramp: [null, look.half, '#f08c2c', '#f6e7cc'],
    specks: Array(look.blues).fill(look.half).concat(['#55c25a', '#c45ad6', '#f6e7cc'])
  };

  function rgba(hex) {
    if (!hex) return [0, 0, 0, 0];
    var n = parseInt(hex.slice(1), 16);
    return [n >> 16, (n >> 8) & 255, n & 255, 255];
  }
  var ramp = pal.ramp.map(rgba), specks = pal.specks.map(rgba), clear = ramp[0];

  // 2 x 2 Bayer: the checker in the lights
  var BAYER = [0, 2, 3, 1].map(function (v) { return (v + .5) / 4; });

  function hash(i) {
    var x = Math.imul(i ^ 0x9e3779b9, 0x85ebca6b);
    x ^= x >>> 13; x = Math.imul(x, 0xc2b2ae35); x ^= x >>> 16;
    return (x >>> 0) / 4294967296;
  }

  function blur(src, w, h, sigma) {
    var r = Math.ceil(sigma * 2.5), k = [], sum = 0, i, x, y, d;
    for (i = -r; i <= r; i++) { k.push(Math.exp(-i * i / (2 * sigma * sigma))); sum += k[k.length - 1]; }
    for (i = 0; i < k.length; i++) k[i] /= sum;
    var tmp = new Float32Array(w * h), out = new Float32Array(w * h);
    for (y = 0; y < h; y++) for (x = 0; x < w; x++) {
      var a = 0;
      for (d = -r; d <= r; d++) a += src[y * w + Math.min(w - 1, Math.max(0, x + d))] * k[d + r];
      tmp[y * w + x] = a;
    }
    for (y = 0; y < h; y++) for (x = 0; x < w; x++) {
      var b = 0;
      for (d = -r; d <= r; d++) b += tmp[Math.min(h - 1, Math.max(0, y + d)) * w + x] * k[d + r];
      out[y * w + x] = b;
    }
    return out;
  }

  // Everything below works in the art's own grid (x, y); the canvas row is y + PAD_T.
  var n = SRC_COLS * SRC_ROWS;
  var tone, grain, pick, bare, hush, sources = [], faceSources = [], faceness = new Float32Array(SRC_COLS * SRC_ROWS);
  var frame = ctx.createImageData(COLS, ROWS), px = frame.data;

  function prepare(img) {
    var off = document.createElement('canvas');
    off.width = SRC_COLS; off.height = SRC_ROWS;
    var o = off.getContext('2d');
    o.drawImage(img, 0, 0, SRC_COLS, SRC_ROWS);
    var a = o.getImageData(0, 0, SRC_COLS, SRC_ROWS).data;
    var ink = new Uint8Array(n), i, x, y;
    for (i = 0; i < n; i++) ink[i] = a[i * 4 + 3] > 127 ? 1 : 0;

    // The figure: anywhere near ink, with enclosed holes filled in
    var near = blur(ink, SRC_COLS, SRC_ROWS, 2.2), outside = new Uint8Array(n), stack = [];
    for (i = 0; i < SRC_COLS; i++) stack.push(i, (SRC_ROWS - 1) * SRC_COLS + i);
    for (i = 0; i < SRC_ROWS; i++) stack.push(i * SRC_COLS, i * SRC_COLS + SRC_COLS - 1);
    while (stack.length) {
      var p = stack.pop();
      if (outside[p] || near[p] > .14) continue;
      outside[p] = 1;
      x = p % SRC_COLS; y = (p / SRC_COLS) | 0;
      if (x > 0) stack.push(p - 1);
      if (x < SRC_COLS - 1) stack.push(p + 1);
      if (y > 0) stack.push(p - SRC_COLS);
      if (y < SRC_ROWS - 1) stack.push(p + SRC_COLS);
    }
    // Pull the figure in by two cells: the search above leaves a bare band around
    // the ink, which would otherwise light up as an outline
    for (var pass = 0; pass < 2; pass++) {
      var grow = outside.slice();
      for (i = 0; i < n; i++) {
        if (outside[i]) continue;
        x = i % SRC_COLS; y = (i / SRC_COLS) | 0;
        if ((x > 0 && outside[i - 1]) || (x < SRC_COLS - 1 && outside[i + 1]) ||
            (y > 0 && outside[i - SRC_COLS]) || (y < SRC_ROWS - 1 && outside[i + SRC_COLS])) grow[i] = 1;
      }
      outside = grow;
    }
    // Count everything outside the figure as full shadow before blurring, so the
    // figure's edge darkens into the black instead of lighting up as a rim
    var dark = new Float32Array(n);
    for (i = 0; i < n; i++) dark[i] = outside[i] ? 1 : ink[i];
    var dense = blur(dark, SRC_COLS, SRC_ROWS, .75);

    // Dead patches: soft blotches of black through the busy orange at the bottom
    // middle, strongest around the chest and fading out toward the face and sides
    var noise = new Float32Array(n);
    for (i = 0; i < n; i++) noise[i] = hash(i + 5 * n);
    noise = blur(noise, SRC_COLS, SRC_ROWS, 2.4);
    var lo = 1, hi = 0;
    for (i = 0; i < n; i++) { lo = Math.min(lo, noise[i]); hi = Math.max(hi, noise[i]); }

    tone = new Float32Array(n); grain = new Float32Array(n); pick = new Uint8Array(n); bare = new Uint8Array(n);
    hush = new Float32Array(n);
    for (i = 0; i < n; i++) {
      tone[i] = outside[i] ? 0 : 1 - dense[i];
      bare[i] = !outside[i] && !ink[i] ? 1 : 0;
      x = i % SRC_COLS; y = (i / SRC_COLS) | 0;
      var dx = (x / SRC_COLS - .55) / .32, dy = (y / SRC_ROWS - .86) / .2;
      var reach = Math.exp(-(dx * dx + dy * dy));
      if (bare[i] && tone[i] > MID && (noise[i] - lo) / (hi - lo) < reach * .62) bare[i] = 0;
      grain[i] = hash(i);
      pick[i] = (hash(i + n) * specks.length) | 0;
      // The face (forehead to chin, ear to hand): full inside, easing out at its edge.
      // There specks turn into the plain blue half-light, and the lights carry no
      // specks and no cream, so the face reads as one clean orange shape
      var hx = (x / SRC_COLS - .62) / .22, hy = (y / SRC_ROWS - .25) / .18;
      hush[i] = look.calm * Math.min(1, Math.max(0, (Math.exp(-(hx * hx + hy * hy)) - .25) / .35));
      if (hash(i + 4 * n) < hush[i]) pick[i] = 0;
      // Pixels that can break away: lit ones, and some of the blue half-light so her
      // darker side sheds too
      if (bare[i] && tone[i] > SHADOW && (tone[i] > MID || hash(i + 3 * n) < .45)) {
        // Mostly from cells a few diagonal steps from her edge, facing the wind, so
        // even short trips leave her; also from the thinned bottom middle
        var run = 0, cx = x, cy = y;
        while (run < 12 && cx < SRC_COLS - 1 && cy > 0 && !outside[(cy - 1) * SRC_COLS + cx + 1]) { cx++; cy--; run++; }
        // and extra from the right side of her face, by the hand
        var fx = (x / SRC_COLS - .73) / .2, fy = (y / SRC_ROWS - .23) / .16;
        var face = Math.exp(-(fx * fx + fy * fy));
        var w = (run < 6 ? 1 : .45) * (1 - face * .6) + reach * .4 + face * .25;
        if (hash(i + 2 * n) < w) sources.push(i);
        if (face > .35) faceSources.push(i);
        faceness[i] = face;
      }
    }
  }

  function put(x, y, c) {
    if (x < 0 || x >= COLS || y < -PAD_T || y >= SRC_ROWS) return;
    var j = ((y + PAD_T) * COLS + x) * 4;
    px[j] = c[0]; px[j + 1] = c[1]; px[j + 2] = c[2]; px[j + 3] = c[3];
  }

  // Tone bands: below SHADOW nothing, loose specks up to MID, a blue scatter up to
  // LIGHT, then orange into the orange and cream checker
  var SHADOW = look.SHADOW, MID = look.MID, LIGHT = look.LIGHT;

  function colourOf(i, x, y, v, g) {
    if (v < SHADOW) return g < .22 ? specks[pick[i]] : clear;
    if (v < MID) return g < .6 ? specks[pick[i]] : clear;
    if (v < LIGHT) return g < .08 ? specks[pick[i]] : ramp[1];
    var u = Math.min(1, (v - LIGHT) / (1 - LIGHT));
    if (g > .96 && hush[i] < .5) return specks[pick[i]];
    var h = hush[i], c0 = look.cream[0] + (look.faceCream[0] - look.cream[0]) * h;
    var gain = look.cream[1] + (look.faceCream[1] - look.cream[1]) * h;
    // On the face the cream keeps to its lit left edge; the rest of the face stays orange
    if (h > 0) u *= 1 - h + h * Math.min(1, Math.max(0, (look.rim[1] - x / SRC_COLS) / (look.rim[1] - look.rim[0])));
    return u > c0 && BAYER[(y & 1) * 2 + (x & 1)] * .8 + g * .2 < (u - c0) * gain ? ramp[3] : ramp[2];
  }

  // Wind: exactly diagonal, one cell right for one cell up, so everything stays on the grid
  var WX = 1, WY = -1;

  // Dashes riding the wind across her; under one the dither is rolled again
  var DASHES = 70, dashes = [], roll = new Int32Array(n).fill(-1);
  function dash(step, spread) {
    return {
      x: ((Math.random() * (SRC_COLS + 30)) | 0) - 30, y: (Math.random() * (SRC_ROWS + 20)) | 0,
      born: step - (spread ? (Math.random() * 9) | 0 : 0),
      life: 5 + ((Math.random() * 5) | 0), len: 3 + ((Math.random() * 5) | 0)
    };
  }
  function gust(step) {
    while (dashes.length < DASHES) dashes.push(dash(step, true));
    for (var d = 0; d < dashes.length; d++) {
      var r = dashes[d], age = step - r.born;
      if (age > r.life) { r = dashes[d] = dash(step, false); age = 0; }
      var hx = r.x + WX * age, hy = r.y + WY * age;
      for (var t = 0; t < r.len; t++) {
        var x = hx - WX * t, y = hy - WY * t;
        if (x >= 0 && x < SRC_COLS && y >= 0 && y < SRC_ROWS) roll[y * SRC_COLS + x] = step;
      }
    }
  }

  // Pixels breaking off. Each moves exactly one cell right and one up at a time,
  // either every step or every other step, for 1 to 15 moves (mostly short), and cools as it goes:
  // its own colour, then blue, then a speck, then out.
  var motes = [], away = new Int32Array(n).fill(-1);
  function release(step) {
    // Gusts: the rate swells and falls over about six seconds
    var rate = 15 + 6 * Math.sin(step / 12);
    var count = Math.floor(rate) + (Math.random() < rate % 1 ? 1 : 0);
    for (var c = 0; c < count && motes.length < 900; c++) {
      // Half come from a hot spot that wanders over her every few seconds, so the
      // busiest place keeps moving; the rest from anywhere lit
      var i0 = sources[(Math.random() * sources.length) | 0];
      // A steady share from the right side of her face
      if (faceSources.length && Math.random() < .06) i0 = faceSources[(Math.random() * faceSources.length) | 0];
      else if (Math.random() < .5) {
        var hx = SRC_COLS * (.5 + .32 * Math.sin(step / 37)), hy = SRC_ROWS * (.5 + .38 * Math.sin(step / 23 + 1));
        for (var t = 0; t < 8; t++) {
          var cand = sources[(Math.random() * sources.length) | 0], ex = (cand % SRC_COLS - hx) / 22, ey = ((cand / SRC_COLS | 0) - hy) / 30;
          if (ex * ex + ey * ey < 1) { i0 = cand; break; }
        }
      }
      // Most leave alone; some leave as a small clump that travels together
      var clump = Math.random() < .3 ? 2 + ((Math.random() * 3) | 0) : 1;
      // Most stop after a few cells; a few carry on much further
      var r = Math.random(), every = Math.random() < .55 ? 1 : 2, moves = 1 + ((r * r * 15) | 0);
      // On her right side, some carry well out into the empty space
      // (not from the face itself, which only sheds a little and not far)
      if (i0 % SRC_COLS > SRC_COLS * .55 && faceness[i0] < .3 && Math.random() < .3) moves = 12 + ((Math.random() * 18) | 0);
      if (faceness[i0] > .3) moves = Math.min(moves, 6);
      for (var q = 0; q < clump; q++) {
        var i = q === 0 ? i0 : i0 + ((Math.random() * 3) | 0) - 1 + (((Math.random() * 3) | 0) - 1) * SRC_COLS;
        if (i < 0 || i >= n || !bare[i] || away[i] > step) continue;
        var x = i % SRC_COLS, y = (i / SRC_COLS) | 0;
        motes.push({ x: x, y: y, born: step, i: i, every: every, moves: moves, c: colourOf(i, x, y, tone[i], grain[i]) });
        // The gap it leaves: a second or two, and only briefly on the face
        away[i] = step + (faceness[i] > .3 ? 4 + ((Math.random() * 6) | 0) : 14 + ((Math.random() * 24) | 0));
      }
    }
  }
  function drift(step) {
    var keep = [];
    for (var m = 0; m < motes.length; m++) {
      var p = motes[m], k = Math.floor((step - p.born) / p.every), f = k / p.moves;
      if (f >= 1) continue;
      keep.push(p);
      // Out over the last stretch: blink more often the older it is
      if (f > .7 && hash(m + step * 131) < (f - .7) / .3) continue;
      var x = p.x + WX * k, y = p.y + WY * k;
      put(x, y, f < .6 ? p.c : f < .8 ? ramp[1] : specks[pick[p.i]]);
      // A faint tail one cell back along the diagonal while it is still bright
      if (f < .6 && k > 0) put(x - WX, y - WY, ramp[1]);
    }
    motes = keep;
  }

  function draw(step) {
    px.fill(0);
    if (step >= 0) { gust(step); release(step); }
    for (var y = 0; y < SRC_ROWS; y++) {
      for (var x = 0; x < SRC_COLS; x++) {
        var i = y * SRC_COLS + x, v = tone[i], g = grain[i], hit = step >= 0 && roll[i] === step;
        if (!bare[i] || away[i] > step) continue;
        // (on the face, a dash lifts the tone only half as much, so eyes and mouth hold)
        if (hit) { v += .12 * (1 - .5 * hush[i]); g = hash(i + step * 7919); }
        var c = colourOf(i, x, y, v, g);
        if (c !== clear) put(x, y, c);
      }
    }
    if (step >= 0) drift(step);
    ctx.putImageData(frame, 0, 0);
  }

  var reduce = window.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches;
  var src = new Image();
  src.src = 'img/portrait.svg';
  window.portraitReady = src.decode().then(function () {
    prepare(src);
    draw(-1);
    if (reduce) return;
    // Count from the first frame's own timestamp, so the first step is never negative
    var start = null, last = -1;
    function tick(now) {
      if (start === null) start = now;
      var step = Math.floor((now - start) / 80);
      if (step !== last) { last = step; draw(step); }
      requestAnimationFrame(tick);
    }
    requestAnimationFrame(tick);
  }).catch(function () {});
})();
