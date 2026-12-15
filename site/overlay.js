// The overlay demo: press Alt+O on the download page and a working copy of Reverie's
// overlay panel opens over it, to click around in. Nothing in it is real: no recording,
// no files, no network, no sound, and nothing is kept once the page closes.
//
// It follows the app's own panel (src/platform/overlay on main): what each control is,
// how it is laid out and how it behaves come from panel.rs and view.rs; colours and
// sizes are in overlay.css, with their sources listed at its top. The Settings rows are
// data (SECTIONS below), so a row is added or changed in one place.
//
// Loading: this script only listens for the key and the hint until the demo is first
// wanted, and the hint shows only once it has run. overlay.css is fetched when the page
// is idle, and the panel is built the first time it opens.

(function () {
  'use strict';

  // The key that opens and closes the demo, spelled as the app spells hotkeys. Matched
  // on the physical key (event.code), so Option+O works on a Mac, where it types a
  // character. The demo's "Open this panel" row starts with it, and changing that row
  // in the demo changes the key the page listens for, until the page is reloaded.
  const OPEN_KEY = 'Alt+O';

  // What the demo shows as the app's version (the release the download button gets).
  const VERSION = '0.5.0';

  const doc = document;
  const html = doc.documentElement;
  let hint = null;
  let pageKey = OPEN_KEY;
  let demo = null;
  let building = null;
  // While the panel is being fetched and built: who asked for it, or null once they
  // have gone (Back from #overlay), so it does not open over a page that has moved on
  let wanted = null;
  let styles = null;

  // ---------------------------------------------------------------------------------
  // The page: the key, the hint, #overlay

  // "Ctrl+Alt+Shift+Win+Key" to what a keydown must carry to match it.
  function parseHotkey(s) {
    const parts = s.split('+');
    const key = parts.pop();
    const has = (m) => parts.indexOf(m) >= 0;
    return { ctrl: has('Ctrl'), alt: has('Alt'), shift: has('Shift'), meta: has('Win'), code: keyCode(key) };
  }

  function keyCode(name) {
    if (/^[A-Z]$/.test(name)) return 'Key' + name;
    if (/^[0-9]$/.test(name)) return 'Digit' + name;
    return name; // F1-F24, Insert, Home, End, PageUp, PageDown, PrintScreen
  }

  function matches(e, combo) {
    const k = parseHotkey(combo);
    return e.code === k.code && e.altKey === k.alt && e.ctrlKey === k.ctrl && e.shiftKey === k.shift && e.metaKey === k.meta;
  }

  // Every key goes through here first, wherever the focus is. While the demo is open, a
  // listening hotkey row takes the key, and the global hotkeys are suspended while the
  // feedback form is open (panel.rs `sync_hotkeys`) or a text field has the focus: in a
  // browser the same keys type (Option+O is "ø" on a Mac) or edit (Ctrl+A). Then the
  // panel's own key, then the app's other global hotkeys.
  doc.addEventListener('keydown', (e) => {
    const shown = demo && demo.isOpen();
    if (shown && demo.takesKey(e)) return;
    if (matches(e, pageKey)) {
      e.preventDefault();
      if (!e.repeat) toggle(doc.activeElement);
      return;
    }
    if (shown) demo.hotkey(e);
  }, true);
  // Print Screen only reports its release
  doc.addEventListener('keyup', (e) => { if (demo && demo.isOpen()) demo.keyUp(e); }, true);

  // This script loads async, so the page may still be parsing when it runs
  function ready() {
    hint = doc.querySelector('.try');
    if (hint) {
      hint.addEventListener('click', () => open(hint));
      // Fetch the stylesheet as soon as someone shows interest
      hint.addEventListener('pointerenter', preload, { once: true });
      hint.addEventListener('focus', preload, { once: true });
    }
    // The hint has kept its place until now (style.css); it shows once it does something
    html.classList.add('rv-ready');
    if (wantsDemo()) open(doc.activeElement, true);
  }
  if (doc.readyState === 'loading') doc.addEventListener('DOMContentLoaded', ready);
  else ready();

  // #overlay opens the demo, and leaving it (Back) closes it again. Focus goes back to
  // what had it, as when the key opens it.
  function wantsDemo() { return location.hash === '#overlay'; }
  window.addEventListener('hashchange', (e) => {
    if (wantsDemo()) open(doc.activeElement, true);
    else if (new URL(e.oldURL).hash === '#overlay') {
      if (demo && demo.isOpen()) demo.close();
      else if (wanted && wanted.byAddress) wanted = null;
    }
  });

  // Fetch overlay.css once the page has finished loading and is idle
  window.addEventListener('load', () => {
    const later = window.requestIdleCallback || ((f) => setTimeout(f, 1200));
    later(preload);
  });

  // Settles when overlay.css has loaded. A failed load is forgotten, so the demo stays
  // shut (unstyled, it would open below the page and leave it inert) and the next try
  // fetches it again.
  function loadStyles() {
    if (styles) return styles;
    styles = new Promise((resolve, reject) => {
      const link = doc.createElement('link');
      link.rel = 'stylesheet';
      link.href = 'overlay.css';
      link.onload = () => resolve();
      link.onerror = () => {
        link.remove();
        styles = null;
        reject(new Error('overlay.css did not load'));
      };
      doc.head.appendChild(link);
    });
    return styles;
  }
  function preload() { loadStyles().catch(() => {}); }

  function toggle(from) {
    if (demo && demo.isOpen()) demo.close();
    else open(from);
  }

  // `byAddress`: asked for by #overlay rather than the key or the hint
  function open(from, byAddress) {
    if (demo) return demo.open(from);
    wanted = { from, byAddress: !!byAddress };
    if (building) return;
    const fonts = doc.fonts ? Promise.all([doc.fonts.load('400 13px Cinnabar'), doc.fonts.load('500 13px Cinnabar')]).catch(() => {}) : null;
    building = Promise.all([loadStyles(), fonts]).then(() => {
      demo = build();
      if (wanted) demo.open(wanted.from);
      wanted = null;
    }).catch((e) => {
      building = null;
      wanted = null;
      console.error('Overlay demo:', e);
    });
  }

  // Shows the page's key on the hint, drawn as two key caps
  function showPageKey() {
    if (!hint) return;
    const caps = hint.querySelector('.try-caps');
    if (!caps) return;
    caps.textContent = '';
    pageKey.split('+').forEach((k, i) => {
      if (i) caps.append(' + ');
      const kbd = doc.createElement('kbd');
      kbd.textContent = k;
      caps.append(kbd);
    });
  }

  // ---------------------------------------------------------------------------------
  // Formatting (format.rs)

  // Rust prints halfway cases to even ("2.25" as "2.2"); toFixed doesn't
  function fixed(x, digits) {
    const k = Math.pow(10, digits);
    const v = x * k;
    let r = Math.round(v);
    if (Math.abs(v - Math.trunc(v)) === 0.5 && r % 2 !== 0) r -= 1;
    return (r / k).toFixed(digits);
  }

  function bytes(n) {
    if (n >= 1e9) return fixed(n / 1e9, 1) + ' GB';
    if (n >= 10e6) return fixed(n / 1e6, 0) + ' MB';
    if (n >= 1e6) return fixed(n / 1e6, 1) + ' MB';
    return fixed(Math.max(n / 1e3, 1), 0) + ' KB';
  }

  function clock(total) {
    const h = Math.floor(total / 3600), m = Math.floor(total / 60) % 60, s = total % 60;
    const two = (n) => String(n).padStart(2, '0');
    return h > 0 ? `${h}:${two(m)}:${two(s)}` : `${m}:${two(s)}`;
  }

  function shortLength(secs) {
    const m = Math.floor(secs / 60), s = secs % 60;
    if (m === 0) return `${s} s`;
    return s === 0 ? `${m} min` : `${m} min ${s} s`;
  }

  function spokenLength(secs) {
    if (secs === 60) return 'minute';
    if (secs >= 120 && secs % 60 === 0) return `${secs / 60} minutes`;
    return `${secs} seconds`;
  }

  // A replay length as typed: "3:30", "1:02:00", "90s", "4m", "1m30s"; a bare number
  // is minutes (format.rs `parse_length`). Range checking is the caller's.
  function parseLength(input) {
    const s = input.trim().toLowerCase();
    if (!s) return null;
    if (s.includes(':')) {
      const parts = s.split(':').map((p) => p.trim());
      if (parts.length > 3 || parts.some((p) => !/^\d+$/.test(p))) return null;
      let total = 0;
      for (let i = 0; i < parts.length; i++) {
        const v = Number(parts[i]);
        if (i > 0 && v >= 60) return null;
        total = total * 60 + v;
      }
      return total;
    }
    if (/^\d+$/.test(s)) return Number(s) * 60;
    const units = { h: 3600, hr: 3600, hrs: 3600, hour: 3600, hours: 3600, m: 60, min: 60, mins: 60, minute: 60, minutes: 60, s: 1, sec: 1, secs: 1, second: 1, seconds: 1 };
    let total = 0;
    const re = /\s*(\d+)\s*([a-z]*)/y;
    let at = 0;
    while (at < s.length) {
      re.lastIndex = at;
      const m = re.exec(s);
      if (!m || !(m[2] in units)) return null;
      total += Number(m[1]) * units[m[2]];
      at = re.lastIndex;
      if (/^\s*$/.test(s.slice(at))) break;
    }
    return total;
  }

  // The replay length's - and +: 15 s steps below a minute, 30 s to 5 minutes, whole
  // minutes above, within 5 s to 30 min (panel.rs `step_length`)
  const LENGTH_RANGE = [5, 1800];
  function stepLength(secs, up) {
    let next;
    if (up) {
      const grid = secs < 60 ? 15 : secs < 300 ? 30 : 60;
      next = (Math.floor(secs / grid) + 1) * grid;
    } else {
      const grid = secs <= 60 ? 15 : secs <= 300 ? 30 : 60;
      next = Math.floor((secs - 1) / grid) * grid;
    }
    return Math.min(Math.max(next, LENGTH_RANGE[0]), LENGTH_RANGE[1]);
  }

  // ---------------------------------------------------------------------------------
  // The few numbers the panel shows that follow the settings: Auto's maximum and the
  // Quality tooltip's sizes (max_bitrate.rs, rate_control.rs), and the buffer's size
  // (config.rs). The demo captures 2560x1440 on a PC with 32 GB, like the app's
  // screenshot fixture.

  const CAPTURE = [2560, 1440];
  const CAPTURE_LABEL = '2560x1440';
  const SYSTEM_RAM_MB = 32768;
  const BUSY_PIXEL_RATE = 2560 * 1440 * 120;
  const busyMbps = { high: 185, ultra: 285 };

  const pixelRate = (fps) => CAPTURE[0] * CAPTURE[1] * fps;
  const scaleRate = (px, measured) => measured * Math.pow(px / BUSY_PIXEL_RATE, 0.75);
  const clipBytes = (mbps, secs) => Math.round(mbps * 1e6 * secs / 8);

  function autoMbps(fps) {
    return Math.min(Math.max(Math.round(scaleRate(pixelRate(fps), 300) / 10) * 10, 20), 400);
  }

  // ---------------------------------------------------------------------------------
  // Sample data

  const DEVICES = {
    mic: [{ id: '', label: 'Windows default (Microphone (Elgato Wave:3))' }, { id: 'wave3', label: 'Microphone (Elgato Wave:3)' }],
    system: [
      { id: '', label: 'Windows default (Speakers (Realtek(R) Audio))' },
      { id: 'speakers', label: 'Speakers (Realtek(R) Audio)' },
      { id: 'headphones', label: 'Headphones (Arctis Nova Pro Wireless)' },
      { id: 'dell', label: 'DELL U2723QE (NVIDIA High Definition Audio)' },
    ],
  };

  // Newest first, as the app lists them. Sizes are about what a busy game costs on High.
  const SAMPLE_CLIPS = [
    { title: 'Destiny 2', when: 'Today 21:03', secs: 60, size: 1.38e9 },
    { title: 'Destiny 2', when: 'Today 20:47', secs: 60, size: 1.21e9 },
    { title: 'Destiny 2', when: 'Today 20:12', secs: 45, size: 0.98e9 },
    { title: 'Counter-Strike 2', when: 'Today 18:30', secs: 862, size: 14.6e9, recording: true },
    { title: 'Counter-Strike 2', when: 'Today 18:02', secs: 60, size: 1.27e9 },
    { title: 'Desktop', when: 'Today 14:15', secs: 60, size: 0.31e9 },
    { title: 'Destiny 2', when: 'Yesterday 23:40', secs: 60, size: 1.36e9 },
    { title: 'Destiny 2', when: 'Yesterday 23:12', secs: 60, size: 1.09e9 },
    { title: 'Desktop', when: 'Yesterday 16:05', secs: 400, size: 2.2e9, recording: true },
    { title: 'Counter-Strike 2', when: 'Dec 12 22:51', secs: 60, size: 1.18e9 },
    { title: 'Destiny 2', when: 'Dec 12 21:30', secs: 60, size: 1.3e9 },
    { title: 'Destiny 2', when: 'Dec 11 20:08', secs: 60, size: 1.33e9 },
  ];
  // The rest of the clips folder, so the heading's total looks like a used folder
  const OTHER_FILES_BYTES = 48.2e9 - SAMPLE_CLIPS.reduce((a, c) => a + c.size, 0);
  const MAX_CARDS = 12;

  // ---------------------------------------------------------------------------------
  // Icons (src/icons.rs): 24 x 24 paths stroked 2 units wide with round ends, or filled;
  // the logo's two parts keep the boxes they were drawn in. Filled paths use the even-odd
  // rule, Direct2D's default.

  const ICONS = {
    Close: 'M18.9991 19L5 5.00098 M19 5L5.00092 18.999',
    Minus: 'M20 12L4 12',
    Plus: 'M12 4V20M20 12H4',
    Folder: 'M13.6656 6.49446H16C18.8284 6.49446 20.2426 6.49446 21.1213 7.37314C22 8.25182 22 9.66603 22 12.4945V14.5C22 17.3284 22 18.7426 21.1213 19.6213C20.2426 20.5 18.8284 20.5 16 20.5H8C5.17157 20.5 3.75736 20.5 2.87868 19.6213C2 18.7426 2 17.3284 2 14.5V8.99183C2 6.65409 2 5.48521 2.61604 4.67881C2.7778 4.46706 2.96706 4.2778 3.17881 4.11604C3.98521 3.5 5.15409 3.5 7.49183 3.5C8.16633 3.5 8.50358 3.5 8.81392 3.60442C8.8976 3.63257 8.97932 3.66623 9.05854 3.70518C9.35239 3.84965 9.59179 4.08719 10.0706 4.56227L10.8483 5.33389C11.4254 5.9066 11.714 6.19295 12.08 6.3437C12.446 6.49446 12.8525 6.49446 13.6656 6.49446Z',
    Chevron: 'M18 9.00005C18 9.00005 13.5811 15 12 15C10.4188 15 6 9 6 9',
    Check: 'M5 14L8.5 17.5L19 6.5',
    Settings: 'M15.5 12C15.5 13.933 13.933 15.5 12 15.5C10.067 15.5 8.5 13.933 8.5 12C8.5 10.067 10.067 8.5 12 8.5C13.933 8.5 15.5 10.067 15.5 12ZM21.011 14.0965C21.5329 13.9558 21.7939 13.8854 21.8969 13.7508C22 13.6163 22 13.3998 22 12.9669V11.0332C22 10.6003 22 10.3838 21.8969 10.2493C21.7938 10.1147 21.5329 10.0443 21.011 9.90358C19.0606 9.37759 17.8399 7.33851 18.3433 5.40087C18.4817 4.86799 18.5509 4.60156 18.4848 4.44529C18.4187 4.28902 18.2291 4.18134 17.8497 3.96596L16.125 2.98673C15.7528 2.77539 15.5667 2.66972 15.3997 2.69222C15.2326 2.71472 15.0442 2.90273 14.6672 3.27873C13.208 4.73448 10.7936 4.73442 9.33434 3.27864C8.95743 2.90263 8.76898 2.71463 8.60193 2.69212C8.43489 2.66962 8.24877 2.77529 7.87653 2.98663L6.15184 3.96587C5.77253 4.18123 5.58287 4.28891 5.51678 4.44515C5.45068 4.6014 5.51987 4.86787 5.65825 5.4008C6.16137 7.3385 4.93972 9.37763 2.98902 9.9036C2.46712 10.0443 2.20617 10.1147 2.10308 10.2492C2 10.3838 2 10.6003 2 11.0332V12.9669C2 13.3998 2 13.6163 2.10308 13.7508C2.20615 13.8854 2.46711 13.9558 2.98902 14.0965C4.9394 14.6225 6.16008 16.6616 5.65672 18.5992C5.51829 19.1321 5.44907 19.3985 5.51516 19.5548C5.58126 19.7111 5.77092 19.8188 6.15025 20.0341L7.87495 21.0134C8.24721 21.2247 8.43334 21.3304 8.6004 21.3079C8.76746 21.2854 8.95588 21.0973 9.33271 20.7213C10.7927 19.2644 13.2088 19.2643 14.6689 20.7212C15.0457 21.0973 15.2341 21.2853 15.4012 21.3078C15.5682 21.3303 15.7544 21.2246 16.1266 21.0133L17.8513 20.034C18.2307 19.8187 18.4204 19.711 18.4864 19.5547C18.5525 19.3984 18.4833 19.132 18.3448 18.5991C17.8412 16.6616 19.0609 14.6226 21.011 14.0965Z',
    Bug: 'M12 20.5C9.24 20.5 7 18.26 7 15.5V12C7 10.07 8.57 8.5 10.5 8.5H13.5C15.43 8.5 17 10.07 17 12V15.5C17 18.26 14.76 20.5 12 20.5Z M9.5 8.5V8C9.5 6.62 10.62 5.5 12 5.5C13.38 5.5 14.5 6.62 14.5 8V8.5M12 12V20.5 M10.4 5.9L8.8 3.5 M13.6 5.9L15.2 3.5M7 11.5L4 9.5 M7 15H3.5 M7.5 18.5L4.5 20.5 M17 11.5L20 9.5 M17 15H20.5 M16.5 18.5L19.5 20.5',
    Pause: 'M8.25 4.5C9.3105 4.5 9.8409 4.4999 10.1704 4.9116C10.4999 5.3235 10.5 5.9867 10.5 7.3125V16.6875C10.5 18.0134 10.4999 18.6765 10.1704 19.0884C9.8409 19.5 9.3105 19.5 8.25 19.5C7.1895 19.5 6.6591 19.5 6.3296 19.0884C6.0001 18.6765 6 18.0134 6 16.6875V7.3125C6 5.9867 6.0001 5.3235 6.3296 4.9116C6.6591 4.4999 7.1895 4.5 8.25 4.5ZM15.75 4.5C16.8105 4.5 17.3409 4.5 17.6705 4.9116C17.9999 5.3235 18 5.9867 18 7.3125V16.6875C18 18.0134 17.9999 18.6765 17.6705 19.0884C17.3409 19.5 16.8105 19.5 15.75 19.5C14.6895 19.5 14.1591 19.5 13.8296 19.0884C13.5001 18.6765 13.5 18.0134 13.5 16.6875V7.3125C13.5 5.9867 13.5001 5.3235 13.8296 4.9116C14.1592 4.5 14.6895 4.5 15.75 4.5Z',
    Play: 'M18.8906 12.846C18.5371 14.189 16.8667 15.138 13.5257 17.0361C10.296 18.8709 8.6812 19.7884 7.37983 19.4196C6.8418 19.2671 6.35159 18.9776 5.95624 18.5787C5 17.6139 5 15.7426 5 12C5 8.2574 5 6.3861 5.95624 5.42132C6.35159 5.02245 6.8418 4.73288 7.37983 4.58042C8.6812 4.21165 10.296 5.12907 13.5257 6.96393C16.8667 8.86197 18.5371 9.811 18.8906 11.154C19.0365 11.7084 19.0365 12.2916 18.8906 12.846Z',
    Info: 'M12 10.9995C12.5519 10.9998 12.9988 11.4481 12.999 12V15.999C12.999 16.5511 12.5521 16.9992 12 16.9995C11.4479 16.9992 10.9995 16.5511 10.9995 15.999V12C10.9998 11.4481 11.4481 10.9998 12 10.9995ZM12.1274 7.0063C12.7576 7.0704 13.2493 7.6031 13.2495 8.25C13.2492 8.9399 12.6901 9.4992 12 9.4995C11.353 9.4993 10.8204 9.0075 10.7563 8.3774L10.749 8.25L10.7563 8.1211C10.8208 7.4915 11.3533 6.9993 12 6.999L12.1274 7.0063Z M12 0.999C18.0747 0.9993 22.9992 5.9252 22.9995 12C22.9992 18.0747 18.0747 22.9992 12 22.9995C5.9253 22.9992 0.9993 18.0747 0.999 12C0.9993 5.9253 5.9253 0.9993 12 0.999ZM12 3C7.0298 3.0003 3.0003 7.0298 3 12C3.0003 16.9701 7.0298 20.9997 12 21C16.9701 20.9997 20.9997 16.9701 21 12C20.9997 7.0298 16.9701 3.0003 12 3Z',
    Gameboy: 'M12 1.9995C15.7496 1.9995 17.6247 1.9998 18.939 2.9546C19.3635 3.263 19.7366 3.6375 20.045 4.062C20.9995 5.3763 21 7.2516 21 11.001V13.0005C21 16.7501 20.9999 18.6252 20.045 19.9395C19.7366 20.3638 19.3633 20.737 18.939 21.0455C17.6247 22.0004 15.7497 22.0005 12 22.0005C8.2503 22.0005 6.3754 22.0004 5.061 21.0455C4.6367 20.737 4.2634 20.3638 3.9551 19.9395C3.0002 18.6252 3 16.7501 3 13.0005V11.001C3 7.2516 3.0004 5.3763 3.9551 4.062C4.2635 3.6375 4.6366 3.263 5.061 2.9546C6.3754 1.9999 8.2505 1.9995 12 1.9995ZM9 14.25C8.586 14.2503 8.25 14.586 8.25 15V16.2495H7.0005C6.5864 16.2495 6.2508 16.5855 6.2505 16.9995C6.2505 17.4137 6.5863 17.7495 7.0005 17.7495H8.25V19.0005C8.2503 19.4143 8.5862 19.7502 9 19.7505C9.4138 19.7502 9.7497 19.4143 9.75 19.0005V17.7495H11.001C11.4148 17.7491 11.751 17.4134 11.751 16.9995C11.7507 16.5858 11.4146 16.2499 11.001 16.2495H9.75V15C9.75 14.5859 9.414 14.2502 9 14.25ZM16.9995 15.2505C16.5855 15.2508 16.2495 15.5865 16.2495 16.0005V18C16.2499 18.4137 16.5858 18.7497 16.9995 18.75C17.4135 18.75 17.7491 18.4139 17.7495 18V16.0005C17.7495 15.5863 17.4137 15.2505 16.9995 15.2505ZM9.4995 6C8.7233 6 8.335 6.0006 8.0288 6.1274C7.6207 6.2966 7.2956 6.6202 7.1265 7.0283C6.9996 7.3346 7.0005 7.7239 7.0005 8.5005C7.0005 9.2766 6.9997 9.665 7.1265 9.9712C7.2956 10.3796 7.6204 10.7044 8.0288 10.8735C8.335 11.0004 8.7234 10.9995 9.4995 10.9995H14.5005C15.2767 10.9995 15.6651 11.0004 15.9713 10.8735C16.3796 10.7044 16.7045 10.3796 16.8735 9.9712C17.0004 9.665 16.9995 9.2766 16.9995 8.5005C16.9995 7.7239 17.0004 7.3346 16.8735 7.0283C16.7045 6.6202 16.3794 6.2966 15.9713 6.1274C15.6651 6.0006 15.2767 6 14.5005 6H9.4995Z',
    Speaker: 'M14 14.8135V9.18646C14 6.04126 14 4.46866 13.0747 4.0773C12.1494 3.68593 11.0603 4.79793 8.88232 7.02192C7.75439 8.17365 7.11085 8.42869 5.50604 8.42869C4.10257 8.42869 3.40084 8.42869 2.89675 8.77262C1.85035 9.48655 2.00852 10.882 2.00852 12C2.00852 13.118 1.85035 14.5134 2.89675 15.2274C3.40084 15.5713 4.10257 15.5713 5.50604 15.5713C7.11085 15.5713 7.75439 15.8264 8.88232 16.9781C11.0603 19.2021 12.1494 20.3141 13.0747 19.9227C14 19.5313 14 17.9587 14 14.8135Z M17 9C17.6254 9.81968 18 10.8634 18 12C18 13.1366 17.6254 14.1803 17 15 M20 7C21.2508 8.36613 22 10.1057 22 12C22 13.8943 21.2508 15.6339 20 17',
    SpeakerMuted: 'M14 14.8135V9.18646C14 6.04126 14 4.46866 13.0747 4.0773C12.1494 3.68593 11.0603 4.79793 8.88232 7.02192C7.75439 8.17365 7.11085 8.42869 5.50604 8.42869C4.10257 8.42869 3.40084 8.42869 2.89675 8.77262C1.85035 9.48655 2.00852 10.882 2.00852 12C2.00852 13.118 1.85035 14.5134 2.89675 15.2274C3.40084 15.5713 4.10257 15.5713 5.50604 15.5713C7.11085 15.5713 7.75439 15.8264 8.88232 16.9781C11.0603 19.2021 12.1494 20.3141 13.0747 19.9227C14 19.5313 14 17.9587 14 14.8135Z M18 10L22 14M18 14L22 10',
    Logo: 'M75.8145 46.1585C81.7667 43.7767 86.602 40.677 89.9334 37.1075C93.2649 33.5381 95 29.5978 95 25.6022C95 18.812 89.9956 12.3 81.0876 7.4987C72.1796 2.69736 60.0978 0 47.5 0C34.9022 0 22.8204 2.69736 13.9124 7.4987C5.00445 12.3 0 18.812 0 25.6022C-4.22672e-06 29.5978 1.73513 33.5381 5.06658 37.1075C8.39802 40.677 13.2333 43.7767 19.1855 46.1585C19.3502 46.2244 19.5285 46.2489 19.7049 46.2297C19.8812 46.2106 20.0502 46.1485 20.1971 46.0488C20.3439 45.9491 20.4642 45.8149 20.5473 45.6579C20.6304 45.5009 20.6738 45.3258 20.6738 45.1481V28.1712C20.6738 28.0725 20.647 27.9757 20.5963 27.8911C20.5456 27.8065 20.4729 27.7373 20.3859 27.6909C16.7885 25.7737 14.6388 23.5122 14.1737 21.1556C13.7086 18.7991 14.9462 16.4389 17.75 14.3353C20.5539 12.2316 24.8152 10.4661 30.0645 9.23319C35.3137 8.0003 41.3471 7.34792 47.5 7.34792C53.6529 7.34792 59.6863 8.0003 64.9355 9.23319C70.1848 10.4661 74.4461 12.2316 77.25 14.3353C80.0538 16.4389 81.2914 18.7991 80.8263 21.1556C80.3612 23.5122 78.2115 25.7737 74.6141 27.6909C74.5271 27.7373 74.4544 27.8065 74.4037 27.8911C74.353 27.9757 74.3262 28.0725 74.3262 28.1712V45.1481C74.3262 45.3258 74.3696 45.5009 74.4527 45.6579C74.5359 45.8149 74.6561 45.9491 74.8029 46.0488C74.9498 46.1485 75.1188 46.2106 75.2951 46.2297C75.4715 46.2489 75.6498 46.2244 75.8145 46.1585ZM60.7186 32.8929V48.9121C60.7186 49.0706 60.7531 49.2272 60.8198 49.3709C60.8865 49.5146 60.9838 49.642 61.1048 49.7441C61.2257 49.8462 61.3675 49.9206 61.5202 49.9621C61.6728 50.0036 61.8327 50.0111 61.9886 49.9842C64.9326 49.476 67.7775 48.8141 70.4828 48.0079C70.7071 47.9411 70.9038 47.8035 71.0436 47.6156C71.1835 47.4277 71.259 47.1996 71.259 46.9652V30.769C71.259 30.5957 71.2177 30.425 71.1386 30.271C71.0594 30.1169 70.9447 29.9841 70.8039 29.8835C70.6632 29.7828 70.5005 29.7173 70.3294 29.6924C70.1583 29.6675 69.9837 29.6839 69.8202 29.7403C67.3668 30.5858 64.6012 31.2872 61.6134 31.8218C61.3625 31.8667 61.1354 31.9986 60.9718 32.1945C60.8082 32.3903 60.7186 32.6375 60.7186 32.8929ZM34.2814 32.8929V48.9121C34.2814 49.0706 34.2469 49.2272 34.1802 49.3709C34.1135 49.5146 34.0162 49.642 33.8952 49.7441C33.7743 49.8462 33.6325 49.9206 33.4798 49.9621C33.3272 50.0036 33.1673 50.0111 33.0114 49.9842C30.0674 49.476 27.2225 48.8141 24.5171 48.0079C24.2929 47.9411 24.0962 47.8035 23.9564 47.6156C23.8165 47.4277 23.741 47.1996 23.741 46.9652V30.769C23.741 30.5957 23.7823 30.425 23.8614 30.271C23.9406 30.1169 24.0553 29.9841 24.1961 29.8835C24.3368 29.7828 24.4995 29.7173 24.6706 29.6924C24.8417 29.6675 25.0163 29.6839 25.1798 29.7403C27.6332 30.5858 30.3987 31.2872 33.3866 31.8218C33.6375 31.8667 33.8646 31.9986 34.0282 32.1945C34.1918 32.3903 34.2814 32.6375 34.2814 32.8929Z',
    Wordmark: 'M-4.07696e-05 0.827808H22.176C25.032 0.851807 27.66 1.31981 30.06 2.2318C32.46 3.11981 34.38 4.58381 35.82 6.62381C37.284 8.63981 38.016 11.3278 38.016 14.6878C38.016 17.5198 37.464 19.8838 36.36 21.7798C35.28 23.6518 33.792 25.1158 31.896 26.1718C30.024 27.2278 27.9 27.9358 25.524 28.2958L37.872 50.4718H28.548L16.56 28.6198H8.35196V50.4718H-4.07696e-05V0.827808ZM8.35196 22.3558H20.052C21.708 22.3558 23.256 21.9958 24.696 21.2758C26.16 20.5558 27.336 19.6078 28.224 18.4318C29.136 17.2558 29.58 15.9838 29.556 14.6158C29.58 13.4158 29.196 12.2638 28.404 11.1598C27.636 10.0558 26.58 9.15581 25.236 8.45981C23.892 7.73981 22.392 7.3798 20.736 7.3798H8.35196V22.3558ZM43.9998 31.8238C44.0478 25.8478 45.7038 21.1078 48.9678 17.6038C52.2318 14.0998 56.7198 12.3478 62.4318 12.3478C66.3198 12.3478 69.5958 13.1878 72.2598 14.8678C74.9238 16.5238 76.9398 18.8038 78.3078 21.7078C79.6758 24.5878 80.3598 27.8758 80.3598 31.5718V33.1198H52.5678C52.6878 35.1118 53.2278 37.0198 54.1878 38.8438C55.1718 40.6438 56.4078 42.1078 57.8958 43.2358C59.4078 44.3638 61.0158 44.9158 62.7198 44.8918C64.0158 44.8918 65.3118 44.6638 66.6078 44.2078C67.9278 43.7278 69.0318 43.1038 69.9198 42.3358C70.8078 41.5438 71.2638 40.6918 71.2878 39.7798L79.5318 39.6358C79.3158 42.2758 78.3678 44.4598 76.6878 46.1878C75.0078 47.9158 72.9078 49.2118 70.3878 50.0758C67.8918 50.9158 65.2998 51.3358 62.6118 51.3358C58.7718 51.3358 55.4598 50.4958 52.6758 48.8158C49.8918 47.1118 47.7438 44.7958 46.2318 41.8678C44.7438 38.9158 43.9998 35.5678 43.9998 31.8238ZM71.8278 27.6118C71.6598 24.9718 70.7838 22.7758 69.1998 21.0238C67.6158 19.2718 65.3598 18.3958 62.4318 18.3958C60.5118 18.3958 58.8438 18.8398 57.4278 19.7278C56.0118 20.6158 54.8838 21.7678 54.0438 23.1838C53.2278 24.5758 52.7238 26.0518 52.5318 27.6118H71.8278ZM86.5237 13.2118H95.1637L105.352 42.5878L115.54 13.2118H124.18L110.428 50.4718H100.24L86.5237 13.2118ZM130.344 31.8238C130.392 25.8478 132.048 21.1078 135.312 17.6038C138.576 14.0998 143.064 12.3478 148.776 12.3478C152.664 12.3478 155.94 13.1878 158.604 14.8678C161.268 16.5238 163.284 18.8038 164.652 21.7078C166.02 24.5878 166.704 27.8758 166.704 31.5718V33.1198H138.912C139.032 35.1118 139.572 37.0198 140.532 38.8438C141.516 40.6438 142.752 42.1078 144.24 43.2358C145.752 44.3638 147.36 44.9158 149.064 44.8918C150.36 44.8918 151.656 44.6638 152.952 44.2078C154.272 43.7278 155.376 43.1038 156.264 42.3358C157.152 41.5438 157.608 40.6918 157.632 39.7798L165.876 39.6358C165.66 42.2758 164.712 44.4598 163.032 46.1878C161.352 47.9158 159.252 49.2118 156.732 50.0758C154.236 50.9158 151.644 51.3358 148.956 51.3358C145.116 51.3358 141.804 50.4958 139.02 48.8158C136.236 47.1118 134.088 44.7958 132.576 41.8678C131.088 38.9158 130.344 35.5678 130.344 31.8238ZM158.172 27.6118C158.004 24.9718 157.128 22.7758 155.544 21.0238C153.96 19.2718 151.704 18.3958 148.776 18.3958C146.856 18.3958 145.188 18.8398 143.772 19.7278C142.356 20.6158 141.228 21.7678 140.388 23.1838C139.572 24.5758 139.068 26.0518 138.876 27.6118H158.172ZM183.271 13.2118H190.867L191.191 22.4998L191.155 23.2198C191.659 20.3158 192.799 18.0478 194.575 16.4158C196.351 14.7598 199.171 13.6918 203.035 13.2118L206.815 12.8878V19.9798H203.611C201.259 20.2438 199.171 20.9638 197.347 22.1398C195.523 23.3158 194.083 24.7558 193.027 26.4598C191.995 28.1398 191.479 29.8798 191.479 31.6798V43.5598H198.607V50.4718H177.007V43.5598H183.271V13.2118ZM221.907 19.0798V13.2118H240.771V43.5598H249.123V50.4718H220.611V43.5598H232.419V19.0798H221.907ZM232.311 -0.000192642H240.879V7.05581H232.311V-0.000192642ZM259.859 31.8238C259.907 25.8478 261.563 21.1078 264.827 17.6038C268.091 14.0998 272.579 12.3478 278.291 12.3478C282.179 12.3478 285.455 13.1878 288.119 14.8678C290.783 16.5238 292.799 18.8038 294.167 21.7078C295.535 24.5878 296.219 27.8758 296.219 31.5718V33.1198H268.427C268.547 35.1118 269.087 37.0198 270.047 38.8438C271.031 40.6438 272.267 42.1078 273.755 43.2358C275.267 44.3638 276.875 44.9158 278.579 44.8918C279.875 44.8918 281.171 44.6638 282.467 44.2078C283.787 43.7278 284.891 43.1038 285.779 42.3358C286.667 41.5438 287.123 40.6918 287.147 39.7798L295.391 39.6358C295.175 42.2758 294.227 44.4598 292.547 46.1878C290.867 47.9158 288.767 49.2118 286.247 50.0758C283.751 50.9158 281.159 51.3358 278.471 51.3358C274.631 51.3358 271.319 50.4958 268.535 48.8158C265.751 47.1118 263.603 44.7958 262.091 41.8678C260.603 38.9158 259.859 35.5678 259.859 31.8238ZM287.687 27.6118C287.519 24.9718 286.643 22.7758 285.059 21.0238C283.475 19.2718 281.219 18.3958 278.291 18.3958C276.371 18.3958 274.703 18.8398 273.287 19.7278C271.871 20.6158 270.743 21.7678 269.903 23.1838C269.087 24.5758 268.583 26.0518 268.391 27.6118H287.687Z',
  };
  const FILLED = { Pause: 1, Play: 1, Info: 1, Gameboy: 1, Logo: 1, Wordmark: 1 };
  const VIEW_BOX = { Logo: '0 0 95 50', Wordmark: '0 0 297 52' };

  const SVG = 'http://www.w3.org/2000/svg';
  function icon(name, stroke) {
    const svg = doc.createElementNS(SVG, 'svg');
    svg.setAttribute('viewBox', VIEW_BOX[name] || '0 0 24 24');
    svg.setAttribute('aria-hidden', 'true');
    svg.setAttribute('class', 'rv-icon');
    const path = doc.createElementNS(SVG, 'path');
    path.setAttribute('d', ICONS[name]);
    if (FILLED[name]) {
      path.setAttribute('fill', 'currentColor');
      path.setAttribute('fill-rule', 'evenodd');
    } else {
      path.setAttribute('fill', 'none');
      path.setAttribute('stroke', 'currentColor');
      path.setAttribute('stroke-width', String(stroke || 2));
      path.setAttribute('stroke-linecap', 'round');
      path.setAttribute('stroke-linejoin', 'round');
    }
    svg.appendChild(path);
    return svg;
  }

  // ---------------------------------------------------------------------------------
  // DOM helpers

  // h('button.rv-btn', { onclick }, child, ...)
  function h(spec, props) {
    const [tag, ...classes] = spec.split('.');
    const el = doc.createElement(tag || 'div');
    if (classes.length) el.className = classes.join(' ');
    for (const k in props || {}) {
      const v = props[k];
      if (v == null) continue;
      if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
      else if (k === 'style') Object.assign(el.style, v);
      else if (k in el && typeof v !== 'string') el[k] = v;
      else el.setAttribute(k, v);
    }
    for (let i = 2; i < arguments.length; i++) {
      const c = arguments[i];
      if (c == null || c === false) continue;
      el.append(c);
    }
    return el;
  }

  // Replaces an element's children only when they would differ, so a refresh never
  // swaps out the node under the pointer in the middle of a click
  const scratch = doc.createElement('div');
  function setKids(el, ...kids) {
    scratch.replaceChildren(...kids);
    if (scratch.innerHTML === el.innerHTML) return;
    el.replaceChildren(...scratch.childNodes);
  }

  // A text run in its own box, lifted so capitals centre (see .t in overlay.css)
  const t = (s, cls) => h('span.t' + (cls ? '.' + cls : ''), null, s);

  // Width of a single line of text, as `Text::measure` gives it: measured outside the
  // scaled panel so the browser's zoom doesn't enter into it.
  let ruler = null;
  function measure(s, size, weight) {
    if (!ruler) {
      ruler = h('span', { 'aria-hidden': 'true', style: { position: 'absolute', left: '-9999px', top: '0', visibility: 'hidden', whiteSpace: 'pre', fontFamily: 'Cinnabar, "Segoe UI", system-ui, sans-serif', fontVariantNumeric: 'tabular-nums', fontFeatureSettings: '"tnum"' } });
      doc.body.appendChild(ruler);
    }
    ruler.style.fontSize = size + 'px';
    ruler.style.fontWeight = String(weight || 400);
    ruler.textContent = s;
    return ruler.getBoundingClientRect().width;
  }

  // How far to lift text, in em, so its capitals sit where the app draws them: the
  // correction render.rs makes with `cap_drop`. Browsers differ in which of the font's
  // vertical metrics place the line, so this measures where this browser puts a
  // capital's middle in a line box, then lowers it by as much as the app's own text
  // sits below that (APP_DROP: the value that best matched the app's screenshots,
  // row by row, in Edge at 100%; about a pixel at 13px).
  const APP_DROP = 0.095;
  function capLift() {
    try {
      const c = doc.createElement('canvas').getContext('2d');
      c.font = '400 100px Cinnabar';
      const capH = c.measureText('H').actualBoundingBoxAscent;
      if (!capH) return null;
      const box = h('div', { style: { position: 'absolute', left: '-9999px', top: '0', font: '400 100px/100px Cinnabar', height: '100px', whiteSpace: 'nowrap' } },
        'H', h('span', { style: { display: 'inline-block', width: '0', height: '0' } }));
      doc.body.appendChild(box);
      const baseline = box.lastChild.getBoundingClientRect().top - box.getBoundingClientRect().top;
      box.remove();
      return (baseline - capH / 2 - 50) / 100 - APP_DROP;
    } catch (e) {
      return null;
    }
  }

  // ---------------------------------------------------------------------------------
  // Thumbnails: small ordered-dither scenes in the page's palette, drawn on a canvas in
  // 3 px cells. No game art.

  const PALETTES = [
    ['#061c4a', '#195ec5', '#eeddbe'],
    ['#383b5a', '#195ec5', '#eeddbe'],
    ['#061c4a', '#383b5a', '#195ec5'],
    ['#195ec5', '#6f93c9', '#eeddbe'],
  ];
  const BAYER = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

  const SCENES = [
    // A low sun over hills
    (u, v, r) => { const hill = 0.72 + 0.06 * Math.sin(u * 7 + r * 5) + 0.03 * Math.sin(u * 19 + r); if (v > hill) return 0.08 + 0.1 * (1 - v); const d = Math.hypot(u - 0.3 - r * 0.4, (v - 0.55) * 1.6); return Math.max(1.1 - d * 3.2, 0.15 + v * 0.55); },
    // A corridor, light at the end
    (u, v, r) => { const d = Math.max(Math.abs(u - 0.5 - (r - 0.5) * 0.3) * 1.2, Math.abs(v - 0.45)); return Math.min(1, Math.pow(1 - d * 1.9, 2) * 1.1 + 0.05); },
    // Ridges
    (u, v, r) => { const k = Math.floor((v + 0.12 * Math.sin(u * 5 + r * 9)) * 5) / 5; return 0.15 + 0.8 * (1 - k); },
    // Light falling across a room
    (u, v, r) => { const b = ((u * 1.3 + v * 0.9 + r) % 0.5) / 0.5; return 0.2 + 0.6 * (b > 0.55 ? 1 : 0.2) * (1 - v * 0.6) + 0.15 * u; },
    // Sky and a horizon line
    (u, v, r) => (v < 0.58 + 0.02 * Math.sin(u * 30 * r) ? 0.25 + 0.75 * (v / 0.6) : 0.12 + 0.25 * Math.abs(Math.sin((u - 0.5) * 9 / (v + 0.2)))),
  ];

  function thumbnail(index, w, hgt) {
    const cell = 3;
    const cw = Math.ceil(w / cell), ch = Math.ceil(hgt / cell);
    const canvas = doc.createElement('canvas');
    canvas.width = cw * cell;
    canvas.height = ch * cell;
    const c = canvas.getContext('2d');
    const scene = SCENES[index % SCENES.length];
    const palette = PALETTES[(index * 3 + 1) % PALETTES.length];
    const r = ((index * 0.618) % 1);
    for (let y = 0; y < ch; y++) {
      for (let x = 0; x < cw; x++) {
        const level = Math.min(Math.max(scene(x / cw, y / ch, r), 0), 1) * 2;
        const threshold = (BAYER[(y % 4) * 4 + (x % 4)] + 0.5) / 16;
        const i = Math.min(Math.floor(level) + (level % 1 > threshold ? 1 : 0), 2);
        c.fillStyle = palette[i];
        c.fillRect(x * cell, y * cell, cell, cell);
      }
    }
    return canvas.toDataURL();
  }

  // ---------------------------------------------------------------------------------
  // The demo

  function build() {
    // Settings, as config.rs has them by default, with the demo's own key for this panel
    const cfg = {
      fps: 120, quality: 'high', max: null, codec: 'av1', seconds: 60, storage: 'disk',
      clipTracks: 'one', recordingTracks: 'mix', mic: '', system: '',
      hotkeys: { save: 'Alt+F10', record: 'Alt+F9', overlay: OPEN_KEY },
      overlayMonitor: 'primary', notice: 'bottom-left', sound: true, volume: 67,
    };
    const DEFAULT_HOTKEYS = Object.assign({}, cfg.hotkeys);

    const state = {
      open: false,
      tab: 'clips',
      replayOn: true,
      buffered: 60,
      recording: null, // seconds, while recording
      autostart: false,
      update: null, // { checking } or { upToDateUntil }
      clips: SAMPLE_CLIPS.map((c, i) => Object.assign({ thumb: i }, c)),
      otherBytes: OTHER_FILES_BYTES,
      confirmDelete: null, // { clip, until }
      dropdown: null, // { key, highlight }
      capture: null, // hotkey field listening
      hotkeyError: null,
      lengthEdit: null, // text being typed, or null
      lengthError: null,
      status: null, // { text, cls, until }
      saveAt: 0,
      saveRestarts: false,
      form: { open: false, kind: 'bug', details: false, note: null },
      closing: false, // while the panel closes, blurs don't commit or cancel anything
    };
    let nextThumb = SAMPLE_CLIPS.length;
    let opener = null;
    let ticker = 0;
    const updaters = [];
    // Controls and floating things, set as they are built or opened
    let uids = 0;
    const selectButtons = {};
    let list = null;
    let tipEl = null, tipFor = null;
    let form = null;
    const formParts = {};
    let recordingClip = null;
    let saver = 0;
    const onUpdate = (f) => { updaters.push(f); return f; };

    const maxMbps = () => (cfg.max == null ? autoMbps(cfg.fps) : cfg.max);
    const streams = { one: 1, two: 2, three: 3, mix: 4 };
    const bufferBytesPerSecond = () => (maxMbps() * 1e6 + streams[cfg.clipTracks] * 192000) / 8;
    const estimatedMb = () => Math.floor(bufferBytesPerSecond() * cfg.seconds / 1e6);
    const autoBufferMb = () => Math.floor(estimatedMb() * 5 / 4) + 64;
    const bufferLimitMb = () => (cfg.storage === 'disk' ? autoBufferMb() : Math.min(autoBufferMb(), Math.max(SYSTEM_RAM_MB / 2, 64)));
    const effectiveSeconds = () => Math.min(Math.floor(bufferLimitMb() * 1e6 / bufferBytesPerSecond()), cfg.seconds);
    // What a second of a busy game costs at these settings, for the header and new clips
    const busyBytesPerSecond = () => clipBytes(Math.min(scaleRate(pixelRate(cfg.fps), busyMbps[cfg.quality]), maxMbps()), 1);

    // -------------------------------------------------------------------------------
    // Settings, as data (panel.rs). Each dropdown: its choices in list order, how to
    // read and write the setting, and whether saving it restarts capture (and so clears
    // the replay buffer, config.rs `needs_capture_restart`).

    const SELECTS = {
      fps: {
        name: 'Frame rate',
        choices: () => [60, 120, 144, 240].map((f) => ({ value: f, label: `${f} fps` })),
        get: () => cfg.fps, set: (v) => { cfg.fps = v; }, restarts: true,
      },
      quality: {
        name: 'Quality',
        choices: () => [
          { value: 'high', label: 'High', detail: 'clean in fast action, smaller files' },
          { value: 'ultra', label: 'Ultra', detail: 'finest detail for editing, larger files' },
        ],
        get: () => cfg.quality, set: (v) => { cfg.quality = v; }, restarts: true,
      },
      max: {
        name: 'Maximum bitrate',
        choices: () => [{ value: null, label: `Auto (${autoMbps(cfg.fps)} Mbps)` }].concat([100, 150, 200, 300, 400].map((m) => ({ value: m, label: `${m} Mbps` }))),
        get: () => cfg.max, set: (v) => { cfg.max = v; }, restarts: true,
        // "Max: Auto" with Auto's number after it in secondary text
        button: () => (cfg.max == null ? ['Max: Auto', `(${autoMbps(cfg.fps)} Mbps)`] : [`Max: ${cfg.max} Mbps`, null]),
      },
      codec: {
        name: 'Codec',
        choices: () => [
          { value: 'av1', label: 'AV1', detail: 'smallest files' },
          { value: 'hevc', label: 'HEVC', detail: 'plays almost everywhere' },
        ],
        get: () => cfg.codec, set: (v) => { cfg.codec = v; }, restarts: true,
      },
      storage: {
        name: 'Replay buffer storage',
        choices: () => [
          { value: 'disk', label: 'SSD', detail: 'a few MB of RAM' },
          { value: 'memory', label: 'Memory', detail: 'nothing written to the SSD' },
        ],
        get: () => cfg.storage, set: (v) => { cfg.storage = v; }, restarts: true,
      },
      clipTracks: { name: 'Clip audio', choices: () => TRACKS, get: () => cfg.clipTracks, set: (v) => { cfg.clipTracks = v; }, restarts: true },
      recordingTracks: { name: 'Recording audio', choices: () => TRACKS, get: () => cfg.recordingTracks, set: (v) => { cfg.recordingTracks = v; }, restarts: true },
      mic: { name: 'Microphone', choices: () => DEVICES.mic.map((d) => ({ value: d.id, label: d.label })), get: () => cfg.mic, set: (v) => { cfg.mic = v; }, restarts: true },
      system: { name: 'System audio', choices: () => DEVICES.system.map((d) => ({ value: d.id, label: d.label })), get: () => cfg.system, set: (v) => { cfg.system = v; }, restarts: true },
      overlayMonitor: {
        name: 'Overlay opens on',
        choices: () => [
          { value: 'primary', label: 'Primary monitor' },
          { value: 'focused', label: "Where you're working", detail: 'the monitor in use' },
        ],
        get: () => cfg.overlayMonitor, set: (v) => { cfg.overlayMonitor = v; }, restarts: false,
      },
      notice: {
        name: 'Saved notice',
        choices: () => [
          { value: 'bottom-left', label: 'Bottom left' },
          { value: 'bottom-right', label: 'Bottom right' },
          { value: 'top-left', label: 'Top left' },
          { value: 'top-right', label: 'Top right' },
          { value: 'off', label: 'Off', detail: 'no card' },
        ],
        get: () => cfg.notice, set: (v) => { cfg.notice = v; }, restarts: false,
      },
      // The gear's menu: app-wide things that aren't capture settings. Rows stay put in
      // every state, so none moves under the pointer.
      menu: {
        name: 'Settings',
        menu: true,
        choices: () => [
          { value: 'autostart', label: 'Start with Windows', detail: 'replay on from sign-in', checkbox: state.autostart, divider: true },
          { value: 'folder', label: 'Change clips folder…', detail: 'Videos\\Reverie' },
          {
            value: 'updates', label: 'Check for updates',
            detail: state.update && state.update.checking ? 'Checking...' : state.update ? 'Up to date' : `Reverie ${VERSION}`,
            disabled: !!(state.update && state.update.checking),
          },
        ],
        get: () => undefined,
        set: (v) => menuChoose(v),
      },
    };

    const TRACKS = [
      { value: 'one', label: 'One track', detail: 'everything mixed' },
      { value: 'two', label: 'Two tracks', detail: 'PC sound and mic apart' },
      { value: 'three', label: 'Three tracks', detail: 'game, other sounds, mic' },
      { value: 'mix', label: 'Mix + separate', detail: 'mixed first, then each apart' },
    ];

    const HOTKEYS = { save: 'Save clip', record: 'Start or stop recording', overlay: 'Open this panel' };

    // Settings dropdowns share one width; the short ones (frame rate, High or Ultra,
    // codec, replay storage) are 104, the audio ones as wide as 380 (view.rs)
    const SELECT_W = 220, SHORT_W = 104, WIDE_W = 380;

    // The Settings tab, top to bottom (view.rs `build_settings`). A row is a label and
    // its controls left to right; `gap` is the space before a control (8 unless said).
    // `lines` gives lines shown under a row or section (warnings, errors).
    const SECTIONS = [
      {
        heading: 'Video',
        rows: [
          {
            label: 'Quality',
            controls: [
              { select: 'fps', width: SHORT_W },
              { select: 'quality', width: SHORT_W, gap: 16 },
              { select: 'max', width: () => maxButtonWidth() },
              { info: 'About the quality options', tip: () => qualityTip() },
            ],
          },
          {
            label: 'Codec',
            controls: [
              { select: 'codec', width: SHORT_W },
              { readonly: CAPTURE_LABEL, width: SELECT_W, name: 'Resolution being captured' },
            ],
          },
          {
            label: 'Replay buffer',
            controls: [
              { length: true },
              { select: 'storage', width: SHORT_W, gap: 16 },
              { info: 'About the replay buffer', tip: () => storageTip() },
              { note: () => lengthNote() },
            ],
            lines: () => ramLines(),
          },
        ],
      },
      {
        heading: 'Audio',
        rows: [
          { label: 'Clip audio', controls: [{ select: 'clipTracks', width: WIDE_W }] },
          { label: 'Recording audio', controls: [{ select: 'recordingTracks', width: WIDE_W }] },
          { label: 'Microphone', controls: [{ select: 'mic', width: WIDE_W }] },
          { label: 'System audio', controls: [{ select: 'system', width: WIDE_W }] },
        ],
      },
      {
        heading: 'Hotkeys',
        rows: [
          { label: HOTKEYS.save, controls: [{ hotkey: 'save' }] },
          { label: HOTKEYS.record, controls: [{ hotkey: 'record' }] },
          { label: HOTKEYS.overlay, controls: [{ hotkey: 'overlay' }] },
        ],
        lines: () => (state.hotkeyError ? [[state.hotkeyError, 'c-red']] : []),
      },
      {
        heading: 'Screens and sound',
        rows: [
          { label: 'Overlay opens on', controls: [{ select: 'overlayMonitor', width: SELECT_W }] },
          { label: 'Saved notice', controls: [{ select: 'notice', width: SELECT_W }] },
          { label: 'Chime volume', controls: [{ slider: 'volume', width: SELECT_W }] },
        ],
      },
    ];

    // The maximum's button is as wide as its longest reading, so nothing after it moves
    function maxButtonWidth() {
      return 11 + measure('Max: Auto ', 14) + measure('(400 Mbps)', 14) + 1 + 32;
    }

    // What High and Ultra do, about how big a busy game's clips get, and what Auto does
    // (format.rs `quality_tooltip`)
    function qualityTip() {
      const px = pixelRate(cfg.fps), max = maxMbps(), secs = cfg.seconds, len = shortLength(secs);
      const lines = [];
      [['high', 'High: clean in fast action, smaller files.'], ['ultra', 'Ultra: finest detail, for editing or zooming in, larger files.']].forEach(([q, what]) => {
        lines.push(what);
        const mbps = Math.min(scaleRate(px, busyMbps[q]), max);
        let line = `In a busy game: a 30 s clip is about ${bytes(clipBytes(mbps, 30))}`;
        if (secs !== 30) line += `, a ${len} clip about ${bytes(clipBytes(mbps, secs))}`;
        lines.push(line + '.');
      });
      lines.push(`Quieter scenes are much smaller; at up to ${max} Mbps a ${len} clip is never more than about ${bytes(clipBytes(max, secs))}.`);
      if (cfg.max == null) lines.push(`Max: Auto picks the maximum from the resolution and frame rate, ${max} Mbps here.`);
      lines.push('Away from 2560x1440 at 120 fps these figures are estimates from one game.');
      return lines;
    }

    // What the running buffer is doing (view.rs `storage_info`)
    function storageTip() {
      const size = bytes(bufferLimitMb() * 1e6);
      return [cfg.storage === 'disk' ? `${size} SSD file` : `Up to ${size} of RAM`, '14.2 GB written today, 3.1 GB this session'];
    }

    // While the length is typed into: its format, or what is wrong with it
    function lengthNote() {
      if (state.lengthError) return [state.lengthError, 'c-red'];
      if (state.lengthEdit != null) return ['Like 3:30, 90s or 4m.', 'c-3'];
      return null;
    }

    // A RAM buffer that won't hold the whole length (view.rs `ram_lines`)
    function ramLines() {
      if (cfg.storage === 'disk') return [];
      const fits = effectiveSeconds();
      if (fits >= cfg.seconds) return [];
      return [
        ["Needs more RAM than Reverie will use (half of this PC's).", 'c-amber'],
        [`It will hold about ${shortLength(fits)} at the maximum bitrate, usually more; lower the maximum bitrate or the length.`, 'c-amber'],
      ];
    }

    // -------------------------------------------------------------------------------
    // The frame: backdrop, panel, the line under it

    const panel = h('div.rv-panel', { tabindex: '-1' });
    // Lists, tooltips and the form float above everything else in the panel
    const floats = h('div.rv-floats');
    const scroller = h('div.rv-scroller', null, panel);
    const closeLine = h('button', { type: 'button', onclick: () => close() }, 'Close');
    const caption = h('p.rv-caption', null,
      h('span', null, 'A working demo. Nothing is recorded or saved', h('span.rv-keys-only', null, '; Esc closes it'), '.'),
      closeLine);
    const frame = h('div.rv-frame', null, scroller, caption);
    const root = h('div.rv', { role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Reverie overlay, a working demo', hidden: '' }, frame);
    const lift = capLift();
    if (lift != null && lift > -0.2 && lift < 0.2) root.style.setProperty('--lift', lift.toFixed(4));

    // A press outside the panel is the window losing focus, which closes the app's
    // overlay (ui.rs WM_ACTIVATE)
    root.addEventListener('pointerdown', (e) => { if (e.target === root || e.target === frame) close(); });

    // -------------------------------------------------------------------------------
    // Header (view.rs `build_header`)

    const header = h('div.rv-header');
    const markW = 95 * 16 / 50;
    const logo = icon('Logo');
    logo.setAttribute('class', 'rv-logo');
    logo.style.width = markW + 'px';
    const wordK = 12 / 50.4718; // capitals 12 tall
    const word = icon('Wordmark');
    word.setAttribute('class', 'rv-word');
    const wordLeft = 24 + markW + 10;
    Object.assign(word.style, { left: wordLeft + 'px', width: 297 * wordK + 'px', height: 52 * wordK + 'px' });
    const wordRight = wordLeft + 297 * wordK;

    const closeBtn = h('button.rv-bare.rv-abs', { type: 'button', 'aria-label': 'Close', style: { left: '872px', top: '16px' }, onclick: () => close() }, icon('Close'));
    const gearBtn = h('button.rv-bare.rv-abs', { type: 'button', style: { left: '836px', top: '16px' } }, icon('Settings'));
    const bugBtn = h('button.rv-bare.rv-abs', { type: 'button', 'aria-label': 'Send feedback or report a bug', 'aria-haspopup': 'dialog', 'aria-expanded': 'false', style: { left: '800px', top: '16px' }, onclick: () => toggleForm() }, icon('Bug'));
    tip(bugBtn, () => ['Send feedback or report a bug']);
    makeSelect(gearBtn, 'menu');
    tip(gearBtn, () => ['Settings']);

    const pauseBtn = h('button.rv-raised.rv-hoverable.rv-framed', { type: 'button', onclick: () => toggleReplay() });
    tip(pauseBtn, () => [state.replayOn ? 'Pause replay' : 'Resume replay']);
    const center = h('div.rv-center', null, pauseBtn);
    const chipsBox = h('div', { style: { display: 'contents' } });
    center.append(chipsBox);

    // A chip: a dot or icon, then text runs. Its width as view.rs works it out, rounded up.
    function chip(dot, iconName, parts) {
      const el = h('div.rv-chip' + (dot ? '.has-dot' : ''));
      if (dot) el.append(h('span.rv-dot' + (dot === 'accent' ? '' : '.' + dot)));
      if (iconName) el.append(icon(iconName));
      parts.forEach(([s, cls]) => el.append(t(s, cls)));
      const content = parts.reduce((a, [s]) => a + measure(s, 12), 0) + 6 * (parts.length - 1);
      const width = Math.ceil((dot ? 8 : 10) * 2 + (dot ? 7 + 6 : 0) + (iconName ? 16 + 6 : 0) + content);
      el.style.width = width + 'px';
      return { el, width };
    }

    onUpdate(() => {
      setKids(pauseBtn, icon(state.replayOn ? 'Pause' : 'Play'));
      pauseBtn.setAttribute('aria-label', state.replayOn ? 'Pause replay' : 'Resume replay');
      const chips = [];
      if (state.replayOn) {
        const held = Math.min(state.buffered, effectiveSeconds());
        chips.push(chip('accent', null, [['Replay ON'], [`${clock(held)} of ${clock(effectiveSeconds())}`, 'c-3'], [bytes(held * busyBytesPerSecond()), 'c-3']]));
      } else {
        chips.push(chip('paused', null, [['Replay paused']]));
      }
      if (state.recording != null) chips.push(chip('red', null, [['Recording'], [clock(state.recording), 'c-3']]));
      chips.push(chip(null, 'Gameboy', [['Destiny 2']]));
      // Centred in the panel, between the logo and the buttons at the right; chips that
      // don't fit are dropped whole, the game first
      const left = wordRight + 16, right = 800 - 16;
      while (chips.length > 1 && 32 + chips.reduce((a, c) => a + 8 + c.width, 0) > right - left) chips.pop();
      const groupW = 32 + chips.reduce((a, c) => a + 8 + c.width, 0);
      setKids(chipsBox, ...chips.map((c) => c.el));
      center.style.left = Math.max(Math.min(Math.round((920 - groupW) / 2), right - groupW), left) + 'px';
    });

    header.append(logo, word, center, bugBtn, gearBtn, closeBtn);

    // Tabs, and the save status at the right of their row
    const tabs = h('div.rv-seg.rv-tabs', { role: 'tablist', 'aria-label': 'Panel' });
    const tabButtons = {};
    [['clips', 'Clips'], ['settings', 'Settings']].forEach(([key, label]) => {
      const b = h('button', { type: 'button', role: 'tab', id: 'rv-tab-' + key, 'aria-controls': 'rv-view-' + key, onclick: () => switchTab(key) }, t(label));
      tabButtons[key] = b;
      tabs.append(b);
    });
    onUpdate(() => {
      for (const key in tabButtons) {
        tabButtons[key].setAttribute('aria-selected', String(state.tab === key));
      }
    });

    const status = h('div.rv-status', { role: 'status' });
    onUpdate(() => {
      const s = state.tab === 'settings' && state.status;
      setKids(status, s ? t(s.text, s.cls) : '');
    });

    // -------------------------------------------------------------------------------
    // Clips (view.rs `build_clips`)

    const clipsView = h('div.rv-view', { id: 'rv-view-clips', role: 'tabpanel', 'aria-labelledby': 'rv-tab-clips' });

    const saveBtn = h('button.rv-btn.rv-primary', { type: 'button', onclick: () => saveClip() });
    const recordBtn = h('button.rv-btn.rv-raised.rv-hoverable', { type: 'button', onclick: () => toggleRecording() });
    const replayBtn = h('button.rv-btn.rv-raised.rv-hoverable', { type: 'button', onclick: () => toggleReplay() });
    const folderBtn = h('button.rv-btn.rv-raised.rv-hoverable.rv-push', { type: 'button' }, icon('Folder'), t('Open folder'));
    onUpdate(() => {
      setKids(saveBtn, t('Save clip'), h('span.rv-kbd', null, t(cfg.hotkeys.save)));
      const rec = state.recording != null;
      setKids(recordBtn, rec ? h('span.rv-dot.red') : '', t(rec ? 'Stop recording' : 'Start recording'), h('span.rv-kbd', null, t(cfg.hotkeys.record)));
      setKids(replayBtn, t(state.replayOn ? 'Pause replay' : 'Resume replay'));
    });
    const actions = h('div.rv-actions', null, saveBtn, recordBtn, replayBtn, folderBtn);

    const recent = h('div.rv-recent');
    onUpdate(() => {
      const total = state.otherBytes + state.clips.reduce((a, c) => a + c.size, 0);
      setKids(recent, t('Recent clips', 'f-body-medium c-2'), t('in', 'c-3'), t('Videos\\Reverie', 'f-body-medium'), t('· ' + bytes(total), 'c-3'));
    });

    // Four columns: (872 - 3 x 14) / 4, floored, and 16:9
    const cardW = Math.floor((872 - 14 * 3) / 4), cardH = Math.round(cardW * 9 / 16);
    const grid = h('div.rv-grid');
    grid.style.setProperty('--card-w', cardW + 'px');
    grid.style.setProperty('--card-h', cardH + 'px');
    const gridViewport = h('div.rv-viewport.rv-grid-viewport', null, grid);
    const gridBar = scrollIndicator(gridViewport, 920 - 10);
    const empty = h('div.rv-empty', null, h('div.rv-empty-title.f-body-medium', null, t('No clips yet')));
    const thumbs = new Map();

    function card(clip) {
      if (!thumbs.has(clip.thumb)) thumbs.set(clip.thumb, thumbnail(clip.thumb, cardW, cardH));
      const confirming = state.confirmDelete && state.confirmDelete.clip === clip;
      const dur = clip.live ? null : clock(clip.secs);
      const meta = `${clip.when} · ${bytes(clip.size)}`;
      const el = h('div.rv-card' + (confirming ? '.active' : ''), { style: { backgroundImage: `url(${thumbs.get(clip.thumb)})` } },
        h('button.rv-card-hit', { type: 'button', 'aria-label': `${clip.title}, ${meta}${dur ? ', ' + dur : ''}${clip.recording ? ', recording' : ''}` }),
        clip.recording ? h('span.rv-badge', null, t('Recording')) : null,
        h('span.rv-card-title.f-body-medium', { style: { width: cardW - 18 - (dur ? measure(dur, 11, 500) + 10 : 0) + 'px' } }, t(clip.title)),
        h('span.rv-card-meta.f-small.c-2', { style: { width: cardW - 18 - (dur ? measure(dur, 11, 500) + 10 : 0) + 'px' } }, t(meta)),
        dur ? h('span.rv-card-dur.f-small-medium', null, t(dur)) : null,
        h('div.rv-card-buttons', null,
          confirming ? null : h('button.rv-float-btn', { type: 'button' }, t('Show in folder')),
          h('button.rv-float-btn' + (confirming ? '.danger' : ''), { type: 'button', onclick: () => deleteClip(clip) }, t(confirming ? 'Click again to delete' : 'Delete'))));
      el.clip = clip;
      return el;
    }

    // Cards are kept between updates and rebuilt only when what they show changes, so
    // hover and focus survive the once-a-second refresh. A recording's card grows in
    // place.
    const cards = new Map();
    const cardSig = (clip) => [clip.thumb, clip.title, clip.when, clip.live ? 'live' : clip.secs + ':' + clip.size, clip.recording,
      !!(state.confirmDelete && state.confirmDelete.clip === clip)].join('|');

    // Focus a card's nth button; its hover buttons only show once the card holds focus
    function focusCardButton(el, n) {
      const buttons = el.querySelectorAll('button');
      buttons[0].focus({ preventScroll: true });
      const target = buttons[Math.min(n, buttons.length - 1)];
      if (target) target.focus({ preventScroll: true });
    }

    onUpdate(() => {
      let lostAt = -1;
      for (const [clip, el] of cards) {
        if (state.clips.indexOf(clip) >= 0) continue;
        if (el.contains(doc.activeElement)) lostAt = [...grid.children].indexOf(el);
        el.remove();
        cards.delete(clip);
        thumbs.delete(clip.thumb);
      }
      state.clips.forEach((clip, i) => {
        const sig = cardSig(clip);
        let el = cards.get(clip);
        if (!el || el.sig !== sig) {
          const next = card(clip);
          next.sig = sig;
          if (el) {
            const focused = el.contains(doc.activeElement) ? [...el.querySelectorAll('button')].indexOf(doc.activeElement) : -1;
            el.replaceWith(next);
            if (focused >= 0) focusCardButton(next, focused);
          }
          cards.set(clip, (el = next));
        }
        if (clip.live) el.querySelector('.rv-card-meta .t').textContent = `${clip.when} \u00b7 ${bytes(clip.size)}`;
        if (grid.children[i] !== el) grid.insertBefore(el, grid.children[i] || null);
      });
      // A deleted card's focus goes to the card that took its place
      if (lostAt >= 0) {
        const el = grid.children[Math.min(lostAt, grid.children.length - 1)];
        if (el) focusCardButton(el, 0);
        else panel.focus({ preventScroll: true });
      }
      empty.hidden = state.clips.length > 0;
      gridViewport.hidden = state.clips.length === 0;
      empty.querySelector('.rv-empty-hint') || empty.append(h('span.rv-empty-hint.f-caption.c-2'));
      setKids(empty.querySelector('.rv-empty-hint'), t(`Press ${cfg.hotkeys.save} to save the last ${spokenLength(effectiveSeconds())}.`));
      gridBar();
    });

    clipsView.append(actions, recent, gridViewport, empty, gridBar.el);

    // -------------------------------------------------------------------------------
    // Settings (view.rs `build_settings`)

    const settingsView = h('div.rv-view', { id: 'rv-view-settings', role: 'tabpanel', 'aria-labelledby': 'rv-tab-settings' });
    const settings = h('div.rv-settings');
    const settingsViewport = h('div.rv-viewport.rv-settings-viewport', null, settings);
    const settingsBar = scrollIndicator(settingsViewport, 920 - 10);

    SECTIONS.forEach((section, si) => {
      if (si > 0) settings.append(h('div.rv-divider'));
      settings.append(h('div.rv-heading', { role: 'heading', 'aria-level': '3' }, t(section.heading)));
      section.rows.forEach((row) => {
        const label = h('div.rv-row-label', { id: uid('rv-label') }, t(row.label));
        const controls = h('div.rv-controls', { role: 'group', 'aria-labelledby': label.id });
        row.controls.forEach((c, i) => {
          const el = control(c, row);
          if (!el) return;
          if (i > 0 && !c.note) el.style.marginLeft = (c.gap || 8) + 'px';
          controls.append(el);
        });
        settings.append(h('div.rv-row', null, label, controls));
        if (row.lines) settings.append(lines(row.lines));
      });
      if (section.lines) settings.append(lines(section.lines));
    });
    settingsView.append(settingsViewport, settingsBar.el);
    onUpdate(() => settingsBar());

    function lines(get) {
      const box = h('div.rv-lines', { role: 'status' });
      onUpdate(() => setKids(box, ...get().map(([s, cls]) => h('p.' + cls, null, t(s)))));
      return box;
    }

    function uid(prefix) { uids += 1; return `${prefix}-${uids}`; }

    // One control of a row, built from its description in SECTIONS
    function control(c, row) {
      if (c.select) {
        const el = h('button.rv-select.rv-raised.rv-hoverable', { type: 'button' });
        el.style.width = (typeof c.width === 'function' ? c.width() : c.width) + 'px';
        makeSelect(el, c.select);
        return el;
      }
      if (c.info) {
        const el = h('button.rv-raised.rv-hoverable.rv-framed', { type: 'button', 'aria-label': c.info }, icon('Info'));
        tip(el, c.tip);
        return el;
      }
      if (c.readonly) {
        return h('div.rv-readonly', { style: { width: c.width + 'px' }, role: 'img', 'aria-label': `${c.name}: ${c.readonly}` }, t(c.readonly));
      }
      if (c.length) return lengthControl();
      if (c.note) {
        const el = h('div.rv-row-note', { role: 'status' });
        onUpdate(() => {
          const note = c.note();
          setKids(el, note ? t(note[0], note[1]) : '');
        });
        return el;
      }
      if (c.hotkey) return hotkeyControl(c.hotkey);
      if (c.slider) return sliderControl(c.width, row.label);
      return null;
    }

    // The replay length: - [field] +. The field shows "1 min" and can be typed into
    // ("3:30", "90s", "4m"); its width fits "29 min 30 s", so nothing after it moves.
    function lengthControl() {
      const box = h('div', { style: { display: 'flex', gap: '8px' } });
      const down = h('button.rv-raised.rv-hoverable.rv-framed', { type: 'button', 'aria-label': 'Shorter', onclick: () => stepReplay(false) }, icon('Minus'));
      const up = h('button.rv-raised.rv-hoverable.rv-framed', { type: 'button', 'aria-label': 'Longer', onclick: () => stepReplay(true) }, icon('Plus'));
      const width = Math.ceil(measure('29 min 30 s', 14) + 2 * 11 + 2);
      const field = h('input.rv-length.rv-well', { type: 'text', 'aria-label': 'Replay buffer length', autocomplete: 'off', spellcheck: 'false', maxlength: '12', style: { width: width + 'px' } });
      field.addEventListener('focus', () => {
        if (state.lengthEdit == null) { state.lengthEdit = ''; refresh(); }
      });
      field.addEventListener('input', () => {
        // Letters, digits, ':' and spaces, not leading (panel.rs `char_input`)
        const clean = field.value.replace(/[^A-Za-z0-9: ]/g, '').replace(/^ +/, '');
        if (clean !== field.value) field.value = clean;
        state.lengthEdit = clean;
        state.lengthError = null;
        refresh();
      });
      field.addEventListener('keydown', (e) => {
        if (e.key === 'Enter') { e.preventDefault(); commitLength(true); }
        else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); state.lengthEdit = null; state.lengthError = null; field.blur(); panel.focus({ preventScroll: true }); refresh(); }
      });
      field.addEventListener('blur', () => { if (state.lengthEdit != null) commitLength(!state.closing); });
      onUpdate(() => {
        const editing = state.lengthEdit != null;
        field.classList.toggle('active', editing);
        field.placeholder = editing ? shortLength(cfg.seconds) : '';
        if (!editing) field.value = shortLength(cfg.seconds);
        else if (field.value !== state.lengthEdit) field.value = state.lengthEdit;
        down.disabled = cfg.seconds <= LENGTH_RANGE[0];
        up.disabled = cfg.seconds >= LENGTH_RANGE[1];
      });
      box.append(down, field, up);
      return box;
    }

    function commitLength(keepEditing) {
      const text = state.lengthEdit;
      if (text == null) return;
      state.lengthEdit = null;
      if (!text.trim()) { state.lengthError = null; refresh(); return; }
      const secs = parseLength(text);
      if (secs != null && secs >= LENGTH_RANGE[0] && secs <= LENGTH_RANGE[1]) {
        state.lengthError = null;
        edit(() => { cfg.seconds = secs; }, true);
      } else if (keepEditing) {
        state.lengthError = 'Type a length from 5 s to 30 min, like 3:30, 90s or 4m.';
        state.lengthEdit = text;
      } else {
        state.lengthError = null;
      }
      refresh();
    }

    function stepReplay(up) {
      state.lengthEdit = null;
      state.lengthError = null;
      edit(() => { cfg.seconds = stepLength(cfg.seconds, up); }, true);
    }

    // A hotkey: its keys as chips; click to listen for a new combination
    function hotkeyControl(field) {
      const btn = h('button.rv-hotkey.rv-well', { type: 'button', 'aria-label': HOTKEYS[field] });
      const reset = h('button.rv-link', { type: 'button', onclick: () => resetHotkey(field) });
      const note = h('div.rv-row-note.c-3', { role: 'status' });
      const box = h('div', { style: { display: 'flex', alignItems: 'center', minWidth: '0' } }, btn, reset, note);
      reset.style.marginLeft = '8px';
      // The keys come from the page's own listener (`takesKey`), wherever the focus is.
      // Safari leaves a clicked button unfocused, so focus it here: a click elsewhere then
      // blurs it, which ends the listening as it does in other browsers.
      btn.addEventListener('click', () => {
        state.hotkeyError = null;
        state.capture = state.capture === field ? null : field;
        if (state.capture) btn.focus({ preventScroll: true });
        refresh();
      });
      btn.addEventListener('blur', () => { if (state.capture === field && !state.closing) { state.capture = null; refresh(); } });
      onUpdate(() => {
        const capturing = state.capture === field;
        btn.classList.toggle('active', capturing);
        // As wide as the widest of the three, at least 136 (view.rs `hotkey_width`)
        btn.style.width = hotkeyFieldWidth() + 'px';
        if (capturing) setKids(btn, t('Press keys', 'rv-listening'));
        else {
          const keys = cfg.hotkeys[field].split('+');
          const kids = [];
          keys.forEach((k, i) => {
            if (i) kids.push(t('+', 'rv-plus'));
            kids.push(h('span.rv-key', null, t(k)));
          });
          setKids(btn, ...kids);
        }
        btn.setAttribute('aria-label', `${HOTKEYS[field]}: ${capturing ? 'press the new combination' : cfg.hotkeys[field]}`);
        const changed = cfg.hotkeys[field] !== DEFAULT_HOTKEYS[field];
        reset.hidden = capturing || !changed;
        setKids(reset, t(`Reset to ${DEFAULT_HOTKEYS[field]}`));
        note.hidden = !capturing;
        setKids(note, capturing ? t('Press the new combination. Esc cancels.') : '');
      });
      return box;
    }

    function hotkeyFieldWidth() {
      const plus = measure('+', 13);
      let w = 136;
      for (const f in cfg.hotkeys) {
        const keys = cfg.hotkeys[f].split('+');
        const chips = keys.reduce((a, k) => a + measure(k, 12, 500) + 14, 0);
        w = Math.max(w, 18 + chips + (plus + 8) * (keys.length - 1));
      }
      return Math.ceil(w);
    }

    const KEY_NAMES = { Insert: 'Insert', Home: 'Home', End: 'End', PageUp: 'PageUp', PageDown: 'PageDown', PrintScreen: 'PrintScreen' };
    const MODIFIERS = ['ShiftLeft', 'ShiftRight', 'ControlLeft', 'ControlRight', 'AltLeft', 'AltRight', 'MetaLeft', 'MetaRight', 'OSLeft', 'OSRight'];

    // A key pressed while a hotkey row listens (panel.rs `finish_capture`, format.rs
    // `hotkey`). Esc cancels; a modifier on its own waits for the real key.
    function captureKey(field, e) {
      if (e.key === 'Escape') { state.capture = null; refresh(); return; }
      if (MODIFIERS.indexOf(e.code) >= 0) return;
      const mods = { ctrl: e.ctrlKey, alt: e.altKey, shift: e.shiftKey, win: e.metaKey };
      if (e.code === 'F4' && mods.alt && !mods.ctrl && !mods.shift && !mods.win) {
        state.hotkeyError = 'Alt+F4 closes windows. Pick another combination.';
        return refresh();
      }
      let key = null;
      let m;
      if ((m = /^Key([A-Z])$/.exec(e.code)) || (m = /^Digit([0-9])$/.exec(e.code))) key = m[1];
      else if (/^F([1-9]|1[0-9]|2[0-4])$/.test(e.code)) key = e.code;
      else if (KEY_NAMES[e.code]) key = KEY_NAMES[e.code];
      if (!key) {
        state.hotkeyError = 'Use F1-F24, A-Z, 0-9, Insert, Home, End, Page Up, Page Down or Print Screen.';
        return refresh();
      }
      if (key.length === 1 && !(mods.ctrl || mods.alt || mods.shift || mods.win)) {
        state.hotkeyError = 'Letters and numbers need Ctrl, Alt or Shift, for example Alt+S.';
        return refresh();
      }
      const parts = [];
      if (mods.ctrl) parts.push('Ctrl');
      if (mods.alt) parts.push('Alt');
      if (mods.shift) parts.push('Shift');
      if (mods.win) parts.push('Win');
      parts.push(key);
      state.capture = null;
      edit(() => { cfg.hotkeys[field] = parts.join('+'); }, false);
      state.hotkeyError = duplicateHotkeys();
      refresh();
    }

    function resetHotkey(field) {
      state.capture = null;
      edit(() => { cfg.hotkeys[field] = DEFAULT_HOTKEYS[field]; }, false);
      state.hotkeyError = duplicateHotkeys();
      refresh();
    }

    function duplicateHotkeys() {
      const fields = Object.keys(HOTKEYS);
      for (let i = 0; i < fields.length; i++) {
        for (let j = i + 1; j < fields.length; j++) {
          const a = fields[i], b = fields[j];
          if (cfg.hotkeys[a] === cfg.hotkeys[b]) {
            return `${cfg.hotkeys[a]} is set for both "${HOTKEYS[a]}" and "${HOTKEYS[b]}". Pick a different combination for one of them.`;
          }
        }
      }
      return null;
    }

    // The chime row (view.rs): a mute button, the slider, its reading, and Test. The mute
    // button and the slider together are as wide as the dropdowns above them.
    // The slider: 0 to 100, Left and Right by 5, Home and End to the ends; dragged from
    // where the thumb was grabbed, or the thumb jumps to a press on the track.
    // The mute button turns the chime off and keeps its level; another click turns it
    // on, at 67 if the level was 0. While the chime can't be heard the reading says
    // "Off" and Test is dimmed; with the sound off the slider is dimmed too.
    // The page plays no sound, so Test here only presses.
    function sliderControl(total, name) {
      const width = total - 32 - 8;
      const heard = () => cfg.sound && cfg.volume > 0;
      const mute = h('button.rv-raised.rv-hoverable.rv-framed', { type: 'button' });
      mute.addEventListener('click', () => {
        const on = heard();
        edit(() => {
          cfg.sound = !on;
          if (!on && cfg.volume === 0) cfg.volume = 67;
        }, false);
      });
      tip(mute, () => [heard() ? 'Mute the chime' : 'Unmute the chime']);
      const fill = h('span.rv-fill');
      const thumb = h('span.rv-thumb');
      const el = h('div.rv-slider', { role: 'slider', tabindex: '0', 'aria-label': name, 'aria-valuemin': '0', 'aria-valuemax': '100', style: { width: width + 'px', marginLeft: '8px' } },
        h('span.rv-track'), fill, thumb);
      // As wide as "100%", so Test stays where it is
      const reading = h('span.rv-reading', { 'aria-hidden': 'true', style: { width: Math.ceil(measure('100%', 14) + 1) + 'px' } });
      const test = h('button.rv-btn.rv-raised.rv-hoverable', { type: 'button', style: { marginLeft: '16px' } }, t('Test'));
      const box = h('div', { style: { display: 'flex', alignItems: 'center' } }, mute, el, reading, test);
      const x0 = 8, span = width - 16;
      const valueAt = (clientX) => {
        const r = el.getBoundingClientRect();
        const x = (clientX - r.left) * width / r.width; // the panel may be scaled
        return Math.min(Math.max(Math.round((x - x0) / span * 100), 0), 100);
      };
      // One pointer drags at a time: a second finger on the track is ignored
      let grab = 0, finger = null;
      el.addEventListener('pointerdown', (e) => {
        if (e.button !== 0 || finger != null) return;
        finger = e.pointerId;
        const r = el.getBoundingClientRect();
        const x = (e.clientX - r.left) * width / r.width;
        const at = x0 + span * cfg.volume / 100;
        grab = Math.abs(x - at) <= 8 ? (x - at) * r.width / width : 0;
        if (grab === 0 && Math.abs(x - at) > 8) setVolume(valueAt(e.clientX));
        el.setPointerCapture(e.pointerId);
        el.classList.add('dragging');
        el.focus({ preventScroll: true });
        e.preventDefault();
      });
      el.addEventListener('pointermove', (e) => { if (e.pointerId === finger) setVolume(valueAt(e.clientX - grab)); });
      const end = (e) => {
        if (e.pointerId !== finger) return;
        finger = null;
        el.classList.remove('dragging');
      };
      el.addEventListener('pointerup', end);
      el.addEventListener('pointercancel', end);
      el.addEventListener('keydown', (e) => {
        const v = cfg.volume;
        const next = { ArrowLeft: v - 5, ArrowDown: v - 5, ArrowRight: v + 5, ArrowUp: v + 5, Home: 0, End: 100, PageDown: v - 10, PageUp: v + 10 }[e.key];
        if (next == null || !cfg.sound) return;
        e.preventDefault();
        setVolume(Math.min(Math.max(next, 0), 100));
      });
      function setVolume(v) {
        if (v === cfg.volume) return;
        edit(() => { cfg.volume = v; }, false);
      }
      let muted = null;
      onUpdate(() => {
        const v = cfg.volume, on = heard();
        if (muted !== !on) {
          muted = !on;
          setKids(mute, icon(on ? 'Speaker' : 'SpeakerMuted'));
          mute.setAttribute('aria-label', on ? 'Mute the chime' : 'Unmute the chime');
        }
        thumb.style.left = x0 + span * v / 100 + 'px';
        fill.style.width = span * v / 100 + 'px';
        fill.hidden = v === 0;
        const text = on ? `${v}%` : 'Off';
        el.setAttribute('aria-valuenow', String(v));
        el.setAttribute('aria-valuetext', text);
        el.setAttribute('aria-disabled', String(!cfg.sound));
        el.tabIndex = cfg.sound ? 0 : -1;
        el.classList.toggle('rv-disabled', !cfg.sound);
        reading.classList.toggle('rv-disabled', !cfg.sound);
        test.disabled = !on;
        setKids(reading, t(text));
      });
      return box;
    }

    // -------------------------------------------------------------------------------
    // Dropdowns (view.rs `build_dropdown_list`, panel.rs `dropdown_key`): the button keeps
    // focus while its list is open; arrows move the highlight, Enter or Space picks.

    function makeSelect(el, key) {
      const def = SELECTS[key];
      selectButtons[key] = el;
      el.setAttribute('role', 'combobox');
      el.setAttribute('aria-haspopup', 'listbox');
      el.setAttribute('aria-expanded', 'false');
      el.setAttribute('aria-label', def.name);
      el.addEventListener('click', () => {
        if (state.dropdown && state.dropdown.key === key) closeDropdown();
        else openDropdown(key);
      });
      el.addEventListener('keydown', (e) => {
        if (state.dropdown) return; // the panel's handler has it
        if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
          // Opening is all this key does; the list's own handler mustn't also move it
          e.preventDefault();
          e.stopPropagation();
          openDropdown(key);
        }
      });
      if (def.menu) {
        el.replaceChildren(icon('Settings'));
        return;
      }
      onUpdate(() => {
        if (def.button) {
          const [label, detail] = def.button();
          setKids(el, t(label), detail ? t(' ' + detail, 'rv-detail') : '', icon('Chevron'));
        } else {
          setKids(el, t(selectLabel(key)), icon('Chevron'));
        }
      });
    }

    function selectLabel(key) {
      const def = SELECTS[key];
      const c = def.choices().find((x) => x.value === def.get());
      return c ? c.label : '';
    }

    const shield = h('div.rv-shield', { hidden: '' });
    shield.addEventListener('pointerdown', (e) => {
      e.preventDefault();
      if (state.dropdown) closeDropdown(true);
      else if (state.form.open) closeForm(false);
    });

    function openDropdown(key) {
      hideTip();
      const def = SELECTS[key];
      const choices = def.choices();
      const chosen = choices.findIndex((c) => c.value === def.get());
      state.dropdown = { key, highlight: Math.max(chosen, 0) };
      selectButtons[key].focus({ preventScroll: true });
      renderList(true);
    }

    function closeDropdown(byPointer) {
      if (!state.dropdown) return;
      const btn = selectButtons[state.dropdown.key];
      state.dropdown = null;
      if (list) list.remove();
      list = null;
      btn.setAttribute('aria-expanded', 'false');
      btn.removeAttribute('aria-activedescendant');
      btn.removeAttribute('aria-controls');
      shield.hidden = true;
      if (byPointer) btn.blur();
      else panTo(boxOf(btn));
      refresh();
    }

    // `opening`: pan so the list and its highlighted row show. Not when an open list is
    // drawn again (the gear menu), which would undo the visitor's own scrolling.
    function renderList(opening) {
      const d = state.dropdown;
      const def = SELECTS[d.key];
      const btn = selectButtons[d.key];
      const anchor = boxOf(btn);
      const choices = def.choices();
      const menu = !!def.menu;
      const lead = menu ? 0 : 16 + 6;
      // As wide as its button, or as its widest row with a detail, at least 168 and at
      // most 380, within the panel
      let widest = Math.max(anchor.w, 168);
      choices.forEach((c) => {
        if (!c.detail) return;
        const full = 8 + 8 + (c.checkbox != null ? 22 : lead) + measure(c.label, 13) + 1 + 24 + measure(c.detail, 12) + 8;
        widest = Math.max(widest, full);
      });
      const w = Math.min(widest, 380, 920 - 16);
      const divider = choices.findIndex((c) => c.divider);
      const listH = 8 + choices.length * 28 + (divider >= 0 ? 9 : 0);
      // Below its button, or above when there is more room there, in the part of the
      // panel the window shows. When it fits the panel itself on one side only, that
      // side: on the other, panning could never reach its far end.
      const shown = shownPart();
      const below = Math.min(shown.y + shown.h, 824) - 8 - (anchor.y + anchor.h + 4);
      const above = anchor.y - 4 - Math.max(shown.y, 0) - 8;
      const fitsBelow = anchor.y + anchor.h + 4 + listH <= 824 - 8;
      const fitsAbove = anchor.y - 4 - listH >= 8;
      const goBelow = fitsBelow !== fitsAbove ? fitsBelow : listH <= below || below >= above;
      const top = goBelow ? anchor.y + anchor.h + 4 : anchor.y - 4 - listH;
      const x = anchor.x + w <= 920 - 8 ? anchor.x : Math.max(anchor.x + anchor.w - w, 8);

      const id = 'rv-list';
      const el = h('div.rv-popover.rv-list', { id, role: 'listbox', 'aria-label': def.name, style: { left: x + 'px', top: Math.max(top, 8) + 'px', width: w + 'px' } });
      choices.forEach((c, i) => {
        const row = h('div.rv-option' + (c.disabled ? '.off' : ''), { id: `${id}-${i}`, role: 'option', 'aria-selected': String(!menu && c.value === def.get()), 'aria-disabled': c.disabled ? 'true' : null });
        if (c.checkbox != null) {
          row.setAttribute('aria-checked', String(c.checkbox));
          row.append(h('span.rv-mark.rv-checkbox' + (c.checkbox ? '.on' : ''), null, icon('Check', 3)));
        } else if (!menu) {
          row.append(h('span.rv-mark', null, c.value === def.get() ? icon('Check') : ''));
        }
        row.append(t(c.label, 'rv-label'));
        if (c.detail) row.append(t(c.detail, 'rv-opt-detail'));
        row.addEventListener('pointermove', () => setHighlight(i));
        row.addEventListener('pointerdown', (e) => e.preventDefault()); // keep focus on the button
        row.addEventListener('click', () => choose(i));
        el.append(row);
        if (i === divider && i + 1 < choices.length) el.append(h('div.rv-list-divider', { role: 'presentation' }));
      });
      el.addEventListener('pointerdown', (e) => e.preventDefault());
      if (list) list.replaceWith(el);
      else floats.append(el);
      list = el;
      btn.setAttribute('aria-expanded', 'true');
      btn.setAttribute('aria-controls', id);
      shield.hidden = false;
      if (opening) panTo(boxOf(el));
      setHighlight(d.highlight, opening);
      refresh();
    }

    // `reveal`: from the keyboard or on opening, pan so the highlighted row shows
    function setHighlight(i, reveal) {
      if (!state.dropdown || !list) return;
      state.dropdown.highlight = i;
      const rows = list.querySelectorAll('.rv-option');
      rows.forEach((r, j) => r.classList.toggle('lit', j === i));
      selectButtons[state.dropdown.key].setAttribute('aria-activedescendant', `rv-list-${i}`);
      if (reveal && rows[i]) panTo(boxOf(rows[i]));
    }

    // Pick a row and close the list; the gear menu's checkbox and updates row leave it
    // open, so the change shows (panel.rs `choose`)
    function choose(i) {
      const d = state.dropdown;
      if (!d) return;
      const def = SELECTS[d.key];
      const c = def.choices()[i];
      if (!c || c.disabled) return;
      if (def.menu) {
        def.set(c.value);
        if (c.value === 'folder') closeDropdown();
        else if (state.dropdown) renderList();
        return;
      }
      closeDropdown();
      if (c.value !== def.get()) edit(() => def.set(c.value), def.restarts);
    }

    function dropdownKey(e) {
      const d = state.dropdown;
      const count = SELECTS[d.key].choices().length;
      const last = count - 1;
      let next = null;
      switch (e.key) {
        case 'Escape': closeDropdown(); break;
        case 'Enter': case ' ': choose(d.highlight); break;
        case 'Tab': closeDropdown(); return; // the browser moves focus on
        case 'ArrowUp': if (e.altKey) closeDropdown(); else next = Math.max(d.highlight - 1, 0); break;
        case 'ArrowDown': next = Math.min(d.highlight + 1, last); break;
        case 'Home': next = 0; break;
        case 'End': next = last; break;
        case 'PageUp': next = Math.max(d.highlight - count, 0); break;
        case 'PageDown': next = Math.min(d.highlight + count, last); break;
        default: return;
      }
      e.preventDefault();
      if (next != null) setHighlight(next, true);
    }

    // The gear menu's rows. None of them reaches outside the page.
    function menuChoose(value) {
      if (value === 'autostart') state.autostart = !state.autostart;
      else if (value === 'updates') {
        // A harmless stand-in for the check: "Checking..." for a moment, then
        // "Up to date" for a few seconds (update.rs `status_line`)
        state.update = { checking: true };
        setTimeout(() => {
          state.update = { upToDateUntil: Date.now() + 4000 };
          if (state.dropdown && state.dropdown.key === 'menu') renderList();
          refresh();
        }, 900);
      }
    }

    // -------------------------------------------------------------------------------
    // Tooltips: below their control, or above when there is no room, within the panel;
    // shown while it is hovered or focused from the keyboard, never while a list or the
    // form is open (view.rs `build_tooltip`)

    function tip(el, lines) {
      el.addEventListener('pointerenter', () => showTip(el, lines));
      el.addEventListener('pointerleave', () => { if (tipFor === el) hideTip(); });
      el.addEventListener('focus', () => { if (el.matches(':focus-visible')) showTip(el, lines); });
      el.addEventListener('blur', () => { if (tipFor === el && !el.matches(':hover')) hideTip(); });
      el.addEventListener('click', () => { if (tipFor === el) showTip(el, lines); });
    }

    function showTip(el, lines) {
      hideTip();
      if (state.dropdown || state.form.open) return;
      const a = boxOf(el);
      const ls = lines();
      tipEl = h('div.rv-tooltip', { role: 'tooltip' }, ...ls.map((l) => h('div', null, t(l))));
      floats.append(tipEl);
      const tw = Math.min(Math.max(...ls.map((l) => measure(l, 12))) + 1 + 20, 920 - 16);
      const th = 16 * ls.length + 12;
      const below = a.y + a.h + 8;
      const y = below + th <= 824 - 8 ? below : a.y - 8 - th;
      const x = Math.max(Math.min(a.x, 920 - 8 - tw), 8);
      Object.assign(tipEl.style, { left: x + 'px', top: Math.max(y, 8) + 'px', width: tw + 'px' });
      tipFor = el;
      tipFor.tipLines = lines;
    }

    function hideTip() {
      if (tipEl) tipEl.remove();
      tipEl = null;
      tipFor = null;
    }

    // -------------------------------------------------------------------------------
    // The feedback form (feedback_form.rs). Sending is the one thing the demo can't do:
    // Send says so instead, and nothing leaves the page.

    function buildForm() {
      const f = state.form;
      const title = h('span', { id: 'rv-form-title' }, t('Report a bug'));
      const kinds = h('div.rv-seg', { role: 'group', 'aria-label': 'Kind' });
      [['bug', 'Bug'], ['feedback', 'Feedback']].forEach(([k, label]) => {
        kinds.append(h('button', { type: 'button', 'data-kind': k, onclick: () => { f.kind = k; f.note = null; updateForm(); } }, t(label)));
      });
      const text = h('textarea.rv-textbox.rv-well', { maxlength: '4000', 'aria-labelledby': 'rv-form-title', spellcheck: 'true' });
      text.addEventListener('input', () => { f.note = null; updateForm(); });
      const info = h('p.rv-form-info', null, t('Sent with your message: app version, Windows version, graphics card, display and recording settings. Reports are posted publicly on GitHub, so leave out anything private.'));
      const link = h('button.rv-link.rv-form-link', { type: 'button', onclick: () => { f.details = !f.details; updateForm(); } });
      const details = h('div.rv-details');
      const note = h('p.rv-form-note', { role: 'status' });
      const count = h('span.rv-form-count');
      const cancel = h('button.rv-btn.rv-raised.rv-hoverable', { type: 'button', onclick: () => closeForm(true) }, t('Cancel'));
      const send = h('button.rv-btn.rv-primary', { type: 'button', onclick: () => demoSend() }, t('Send'));
      form = h('div.rv-popover.rv-form', { role: 'dialog', 'aria-labelledby': 'rv-form-title', hidden: '' },
        h('div.rv-form-head', null, title, kinds),
        text,
        h('div.rv-form-body', null, info, link, details, note),
        h('div.rv-form-foot', null, count, cancel, send));
      form.addEventListener('keydown', (e) => {
        if (e.key === 'Enter' && e.ctrlKey) { e.preventDefault(); demoSend(); }
      });
      Object.assign(formParts, { title, kinds, text, link, details, note, count, send });
      floats.append(form);
    }

    function updateForm() {
      const f = state.form, p = formParts;
      setKids(p.title, t(f.kind === 'bug' ? 'Report a bug' : 'Send feedback'));
      p.kinds.querySelectorAll('button').forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.kind === f.kind)));
      p.text.placeholder = f.kind === 'bug' ? 'What happened, and what did you expect?' : 'What would make the app better?';
      setKids(p.link, t(f.details ? 'Hide what is sent' : 'Show exactly what is sent'));
      p.link.setAttribute('aria-expanded', String(f.details));
      p.details.hidden = !f.details;
      if (f.details) {
        const max = cfg.max == null ? `Max Auto (${autoMbps(cfg.fps)} Mbps)` : `Max ${cfg.max} Mbps`;
        const where = cfg.storage === 'disk' ? 'on the SSD' : 'in memory';
        const rows = [
          ['App version', VERSION],
          ['Windows', 'Windows 11 26300.7019'],
          ['Graphics card', 'NVIDIA GeForce RTX 5090'],
          ['Display', '2560x1440 at 240 Hz'],
          ['Settings', `${cfg.codec === 'av1' ? 'AV1' : 'HEVC'}, ${cfg.fps} fps, ${cfg.quality === 'high' ? 'High' : 'Ultra'}, ${max}, ${shortLength(cfg.seconds)} buffer ${where}`],
        ];
        setKids(p.details, ...rows.flatMap(([k, v]) => [h('div', null, t(k)), h('div', null, t(v))]));
      }
      p.note.hidden = !f.note;
      setKids(p.note, f.note ? t(f.note) : '');
      const units = p.text.value.length;
      setKids(p.count, units >= 3600 ? t(`${units.toLocaleString('en-US')} of 4,000 characters`, units >= 4000 ? 'c-amber' : 'c-3') : '');
      p.send.disabled = !p.text.value.trim();
    }

    function demoSend() {
      if (!formParts.text.value.trim()) return;
      state.form.note = 'This is a demo, so nothing was sent. Reports go out from the app itself.';
      updateForm();
    }

    function toggleForm() {
      if (state.form.open) closeForm(true);
      else openForm();
    }

    function openForm() {
      closeDropdown();
      hideTip();
      if (!form) buildForm();
      state.form.open = true;
      form.hidden = false;
      shield.hidden = false;
      bugBtn.setAttribute('aria-expanded', 'true');
      updateForm();
      formParts.text.focus({ preventScroll: true });
    }

    // Closing keeps what was typed, as the app does until it quits
    function closeForm(focusButton) {
      if (!state.form.open) return;
      state.form.open = false;
      form.hidden = true;
      shield.hidden = true;
      bugBtn.setAttribute('aria-expanded', 'false');
      if (focusButton) bugBtn.focus({ preventScroll: true });
      else panel.focus({ preventScroll: true });
    }

    // -------------------------------------------------------------------------------
    // What the buttons do, in memory

    // Edit a setting; it "saves" a moment later, as the app autosaves (panel.rs `edit`)
    function edit(f, restarts) {
      f();
      state.status = { text: 'Saving…', cls: 'c-3', until: Infinity };
      state.saveAt = Date.now() + 800;
      state.saveRestarts = state.saveRestarts || restarts;
      if (cfg.hotkeys.overlay !== pageKey) {
        pageKey = cfg.hotkeys.overlay;
        showPageKey();
      }
      refresh();
    }

    function finishSave() {
      state.saveAt = 0;
      const clash = duplicateHotkeys();
      if (clash) {
        state.hotkeyError = clash;
        state.status = { text: 'Not saved: fix the hotkeys.', cls: 'c-red', until: Infinity };
      } else if (state.saveRestarts) {
        // Capture restarts with the new settings, which clears the buffer
        state.buffered = 0;
        state.status = { text: state.recording != null ? 'Saved. Applies when the recording stops.' : 'Saved. The replay buffer restarted.', cls: 'c-2', until: Date.now() + 4000 };
      } else {
        state.status = { text: 'Saved.', cls: 'c-2', until: Date.now() + 4000 };
      }
      state.saveRestarts = false;
    }

    function toggleReplay() {
      state.replayOn = !state.replayOn;
      if (state.replayOn) state.buffered = 0;
      if (tipFor === pauseBtn) showTip(pauseBtn, tipFor.tipLines);
      refresh();
    }

    function now() {
      const d = new Date();
      return `Today ${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
    }

    function addClip(clip) {
      state.clips.unshift(Object.assign({ thumb: nextThumb++ }, clip));
      // Older ones scroll off the list into the rest of the folder
      while (state.clips.length > MAX_CARDS) state.otherBytes += state.clips.pop().size;
    }

    // Saves the last stretch of the buffer as a new card at the front
    function saveClip() {
      if (!state.replayOn || state.buffered < 1) return;
      const secs = Math.min(state.buffered, effectiveSeconds());
      addClip({ title: 'Destiny 2', when: now(), secs, size: secs * busyBytesPerSecond() });
      refresh();
    }

    function toggleRecording() {
      if (state.recording == null) {
        state.recording = 0;
        // It keeps the settings it started with: changes apply when it stops (app.rs waits
        // for it before restarting capture)
        addClip({ title: 'Destiny 2', when: now(), secs: 0, size: 0, recording: true, live: true, rate: busyBytesPerSecond() });
        recordingClip = state.clips[0];
      } else {
        if (recordingClip) {
          recordingClip.live = false;
          recordingClip.secs = state.recording;
        }
        recordingClip = null;
        state.recording = null;
      }
      refresh();
    }

    // Delete asks twice: "Click again to delete" for 3 seconds
    function deleteClip(clip) {
      if (state.confirmDelete && state.confirmDelete.clip === clip && Date.now() < state.confirmDelete.until) {
        state.confirmDelete = null;
        state.clips = state.clips.filter((c) => c !== clip);
        if (clip === recordingClip) { recordingClip = null; state.recording = null; }
      } else {
        state.confirmDelete = { clip, until: Date.now() + 3000 };
      }
      refresh();
    }

    function switchTab(key) {
      if (state.tab === key) return;
      state.tab = key;
      closeDropdown();
      state.capture = null;
      if (state.lengthEdit != null) commitLength(false);
      hideTip();
      refresh();
    }

    // Once a second: the buffer fills, a recording runs, notes time out
    function tick() {
      const at = Date.now();
      if (state.replayOn && state.buffered < effectiveSeconds()) state.buffered += 1;
      if (state.recording != null) {
        state.recording += 1;
        if (recordingClip) recordingClip.size = state.recording * recordingClip.rate;
      }
      if (state.saveAt && at >= state.saveAt) finishSave();
      if (state.status && at >= state.status.until) state.status = null;
      if (state.confirmDelete && at >= state.confirmDelete.until) state.confirmDelete = null;
      if (state.update && state.update.upToDateUntil && at >= state.update.upToDateUntil) {
        state.update = null;
        if (state.dropdown && state.dropdown.key === 'menu') renderList();
      }
      refresh();
    }

    // Saves are quicker than a whole tick
    function pollSave() {
      if (state.saveAt && Date.now() >= state.saveAt) { finishSave(); refresh(); }
    }

    // -------------------------------------------------------------------------------
    // Layout helpers

    // A control's box in the panel's own coordinates, whatever the panel's scale
    function boxOf(el) {
      let x = 0, y = 0;
      for (let n = el; n && n !== panel; n = n.offsetParent) { x += n.offsetLeft; y += n.offsetTop; }
      for (let n = el.parentElement; n && n !== panel; n = n.parentElement) { x -= n.scrollLeft; y -= n.scrollTop; }
      return { x, y, w: el.offsetWidth, h: el.offsetHeight };
    }

    // The thin bar in the right gutter of what scrolls (view.rs `scrollbar`)
    function scrollIndicator(viewport, x) {
      const el = h('div.rv-scrollbar', { hidden: '' });
      const update = () => {
        const vh = viewport.clientHeight, ch = viewport.scrollHeight, max = ch - vh;
        el.hidden = max <= 0 || !vh;
        if (el.hidden) return;
        const top = viewport.offsetTop + 8, track = vh - 16;
        const thumb = Math.min(Math.max(track * vh / ch, Math.min(24, track)), track);
        Object.assign(el.style, { left: x + 'px', top: top + (track - thumb) * (viewport.scrollTop / max) + 'px', height: thumb + 'px' });
      };
      viewport.addEventListener('scroll', update, { passive: true });
      update.el = el;
      return update;
    }

    let rescue = 0;
    function refresh() {
      clipsView.hidden = state.tab !== 'clips';
      settingsView.hidden = state.tab !== 'settings';
      updaters.forEach((f) => f());
      if (state.open && !rescue) rescue = setTimeout(keepFocus, 0);
    }

    // A control that hides itself (a reset link once used) drops focus to the page; keep
    // it in the panel so Tab and Esc still work there. Looked at once the event that
    // refreshed is over: while Tab moves on from a field, the page has the focus for a
    // moment, between the field's blur and the next control's focus.
    function keepFocus() {
      rescue = 0;
      const a = doc.activeElement;
      const lost = !a || a === doc.body || !a.isConnected || (panel.contains(a) && a !== panel && !a.getClientRects().length);
      if (state.open && lost) panel.focus({ preventScroll: true });
    }

    panel.append(header, tabs, status, clipsView, settingsView, shield, floats);

    // -------------------------------------------------------------------------------
    // Keys inside the demo (panel.rs `panel_key`): a listening hotkey row takes every
    // key; then an open list; then the form; Esc closes the panel last.

    root.addEventListener('keydown', (e) => {
      if (state.capture) return; // `takesKey` has it
      if (state.dropdown) return dropdownKey(e);
      if (e.key === 'Tab') return trapTab(e);
      if (e.key !== 'Escape') return;
      e.preventDefault();
      if (state.form.open) closeForm(true);
      else if (state.lengthEdit != null) { state.lengthEdit = null; state.lengthError = null; panel.focus(); refresh(); }
      else close();
    });

    // Keys the page's listener hands over first, wherever the focus is. A listening hotkey
    // row takes every key (panel.rs `finish_capture`); the global hotkeys are suspended
    // while the form is open or a text field has the focus.
    function takesKey(e) {
      if (state.capture) {
        e.preventDefault();
        e.stopPropagation();
        captureKey(state.capture, e);
        return true;
      }
      const a = doc.activeElement;
      return state.form.open || (!!a && root.contains(a) && (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA'));
    }

    function keyUp(e) {
      if (state.capture && e.code === 'PrintScreen') { e.preventDefault(); captureKey(state.capture, e); }
    }

    // The app's other global hotkeys, with the keys as set now: Save clip and Start or
    // stop recording. The app registers them without repeat (tray.rs `MOD_NOREPEAT`). A
    // key the browser keeps for itself never gets here.
    function hotkey(e) {
      const act = matches(e, cfg.hotkeys.save) ? saveClip : matches(e, cfg.hotkeys.record) ? toggleRecording : null;
      if (!act) return;
      e.preventDefault();
      if (!e.repeat) act();
    }

    // Tab and Shift+Tab stay inside the panel, or inside the form while it is open
    function trapTab(e) {
      const scope = state.form.open ? form : root;
      const all = [...scope.querySelectorAll('button, input, textarea, [tabindex="0"]')].filter((el) => !el.disabled && !el.closest('[hidden]') && el.offsetParent !== null);
      if (!all.length) return;
      const i = all.indexOf(doc.activeElement);
      let next;
      if (e.shiftKey) next = i <= 0 ? all[all.length - 1] : all[i - 1];
      else next = i < 0 || i === all.length - 1 ? all[0] : all[i + 1];
      e.preventDefault();
      next.focus();
      // Keep it in view in a scrolled viewport (panel.rs `scroll_into_view`)
      const vp = next.closest('.rv-viewport');
      if (vp) {
        const b = boxOf(next), v = boxOf(vp);
        const top = b.y - v.y, bottom = top + b.h;
        if (top < 8) vp.scrollTop += top - 8;
        else if (bottom > vp.clientHeight - 8) vp.scrollTop += bottom - vp.clientHeight + 8;
      }
    }

    // -------------------------------------------------------------------------------
    // Fit: the panel at its own size, or scaled down to fit the window. When that would
    // make the text too small to read (a phone, a short window, a high browser zoom), it
    // is shown at a readable scale instead and panned with a finger or the wheel: as
    // large as fills one side of the window, up to PAN_SCALE, and never under PAN_MIN,
    // where the panel's 13px text is drawn at 10px.

    const WHOLE_MIN = 0.7, PAN_SCALE = 0.85, PAN_MIN = 10 / 13;
    let scale = 1, panning = false;
    function fit() {
      const w = window.innerWidth - 32, hh = window.innerHeight - 32 - 34;
      const whole = Math.min(1, w / 920, hh / 824);
      const pan = whole < WHOLE_MIN;
      const s = pan ? Math.max(Math.min(PAN_SCALE, Math.max(w / 920, hh / 824)), PAN_MIN) : whole;
      scale = s;
      panning = pan;
      root.classList.toggle('rv-pan', pan);
      panel.style.zoom = String(s);
      // A browser without `zoom` scales with a transform and a sized frame instead
      if (!('zoom' in panel.style)) {
        panel.style.transform = `scale(${s})`;
        panel.style.transformOrigin = '0 0';
        scroller.style.width = 920 * s + 'px';
        scroller.style.height = 824 * s + 'px';
      }
      // Centring can leave the panel on a half pixel, which blurs every line of text
      frame.style.left = frame.style.top = '';
      const r = scroller.getBoundingClientRect();
      frame.style.left = Math.round(r.left) - r.left + 'px';
      frame.style.top = Math.round(r.top) - r.top + 'px';
    }

    // The part of the panel the window shows, in panel units: all of it, or while
    // panning, what the frame is scrolled to
    function shownPart() {
      if (!panning) return { x: 0, y: 0, w: 920, h: 824 };
      return { x: scroller.scrollLeft / scale, y: scroller.scrollTop / scale, w: scroller.clientWidth / scale, h: scroller.clientHeight / scale };
    }

    // While panning, pans the frame so a box of the panel shows, as panel.rs
    // `scroll_into_view` does for the panel's own lists
    function panTo(b) {
      if (!panning) return;
      const v = shownPart();
      if (b.y < v.y) scroller.scrollTop = Math.floor(b.y * scale);
      else if (b.y + b.h > v.y + v.h) scroller.scrollTop = Math.ceil((b.y + b.h) * scale - scroller.clientHeight);
      if (b.x < v.x) scroller.scrollLeft = Math.floor(b.x * scale);
      else if (b.x + b.w > v.x + v.w) scroller.scrollLeft = Math.ceil((b.x + b.w) * scale - scroller.clientWidth);
    }

    // -------------------------------------------------------------------------------
    // Opening and closing

    const hero = doc.querySelector('main');

    function openDemo(from) {
      if (state.open) return;
      state.open = true;
      // Focus goes back where it was: the hint, the download link, or nowhere
      opener = from && from !== doc.body && from !== doc.documentElement ? from : null;
      if (!root.isConnected) doc.body.append(root);
      root.hidden = false;
      fit();
      html.classList.add('rv-open');
      if (hero) hero.inert = true;
      refresh();
      panel.focus({ preventScroll: true });
      window.addEventListener('resize', fit);
      ticker = setInterval(tick, 1000);
      saver = setInterval(pollSave, 100);
    }

    function closeDemo() {
      if (!state.open) return;
      state.closing = true;
      closeDropdown();
      hideTip();
      if (state.form.open) closeForm(false);
      state.capture = null;
      if (state.lengthEdit != null) commitLength(false);
      if (doc.activeElement && root.contains(doc.activeElement)) doc.activeElement.blur();
      state.closing = false;
      state.open = false;
      root.hidden = true;
      html.classList.remove('rv-open');
      if (hero) hero.inert = false;
      window.removeEventListener('resize', fit);
      clearInterval(ticker);
      clearInterval(saver);
      if (state.saveAt) finishSave();
      if (location.hash === '#overlay') history.replaceState(null, '', location.pathname + location.search);
      if (opener && opener.isConnected) opener.focus({ preventScroll: true });
    }

    refresh();

    return {
      open: openDemo,
      close: closeDemo,
      isOpen: () => state.open,
      takesKey,
      keyUp,
      hotkey,
    };
  }

  function close() { if (demo) demo.close(); }
})();
