# rewind

An always-on replay buffer and recorder for Windows and NVIDIA GPUs. It sits in the tray from login, keeps the last N seconds of your screen in RAM, and saves them as an MP4 when you press a hotkey. It can also record full-length videos, and Alt+P opens a panel over whatever you're doing.

It is built to fix three problems with NVIDIA Instant Replay:

- **It never stops recording.** It captures the whole monitor through Windows' own screen capture API, so alt-tab, DRM video, Discord and password managers don't stop the buffer. Protected windows simply record as black.
- **Separate audio tracks.** Every clip has three AAC tracks:
  1. **Mix:** everything, plus the mic. Ordinary players play this one.
  2. **Game:** only the game's own audio, via Windows 11 per-process capture.
  3. **Mic:** only the mic.
- **The buffer lives in RAM**, not in a temp file rewritten on the SSD all day.

Video is AV1 from NVENC by default, at native resolution and a constant frame rate (120 fps by default), at the bitrate you set. AV1 gives smaller files than HEVC at the same quality, and it plays everywhere on Windows 11 and in Discord. HEVC is still available (`video.codec = "hevc"`). On a GPU without AV1 encoding (anything before the RTX 40 series), rewind falls back to HEVC on its own and logs a warning.

**Anti-cheat safety comes first.** [ANTICHEAT.md](ANTICHEAT.md) lists what rewind never does, and `tests/anticheat_guard.rs` enforces it. The main rules:
- No handles to game processes, no injection, no hooks.
- No input simulation, no admin rights, no drivers.
- No in-game overlay. The Alt+P panel is an ordinary window, like alt-tabbing to another app. It is never drawn into the game, never kept on top, and uses the normal Windows cursor.

## Status

Everything is written. The parts that don't need Windows are tested on macOS; the Windows parts compile but **have not run yet**.

| Part | State |
|---|---|
| Replay ring (GOP-aligned eviction, clip snapshot) | Unit-tested |
| MP4 writer (HEVC + multiple AAC tracks, B-frames, edit lists) | Tested against ffmpeg: decoded frames and samples match the source exactly |
| MP4 writer, AV1 (`av01`/`av1C`, OBU parsing, hidden ALTREF frames, `colr`) | Tested against ffmpeg (SVT-AV1 source, dav1d decode): decoded frames and samples match the source exactly |
| Audio timeline (gap fill, overlap trim, drift correction, shared grid) | Unit-tested |
| Settings file and hotkey parsing | Unit-tested |
| Anti-cheat API guard | Test passes |
| Monitor capture (Windows.Graphics.Capture) | Compiles; untested |
| NVENC AV1 and HEVC encode (direct SDK 13.0, B-frames, VBR, AV1-to-HEVC fallback) | Compiles; untested. The AV1 temporal-unit regrouping is tested on macOS |
| WASAPI system, mic and game capture, and AAC encoding (Media Foundation) | Compiles; untested |
| Full-length recording (streamed MP4, any length) | Writer tested against ffmpeg; Windows side compiles, untested |
| Alt+P overlay (Direct2D panel: status, clips gallery, settings) | Compiles; untested |
| Tray, hotkeys, notifications, start-with-Windows | Compiles; untested |
| Self-update (latest.json parsing, version compare, minisign + SHA-256 verification) | Unit-tested, including a real minisign signature |
| Self-update (WinHTTP download, exe swap, restart) | Compiles; untested |
| H.264, HDR | Not started |

## Using it

1. Copy `rewind.exe` anywhere, for example `C:\Tools\rewind\`, and run it. A tray icon appears.
2. The hotkeys:

   | Key | Does |
   |---|---|
   | **Alt+F10** | Save the last 2 minutes to `Videos\rewind\` |
   | **Alt+F9** | Start or stop a full-length recording |
   | **Alt+P** | Open or close the overlay |

   If NVIDIA's overlay still owns one of these, rewind shows a notification; change it in Settings.
3. **The overlay (Alt+P)** is a centered panel with:
   - replay status, how much is buffered, and a Save clip button;
   - Start/Stop recording with the running time;
   - your recent clips with thumbnails (click to play; right-click to show in folder or delete to the Recycle Bin);
   - quick settings: bitrate, fps, audio tracks, the microphone and the output whose sound is recorded (each "Windows default" or a specific device), hotkeys (click one and press the new combo), and replay length (presets from 30 s to 10 min, or any custom length up to 30 min). Applying them restarts capture, which clears the buffer.

   The replay buffer lives in RAM, so its length costs memory: about 0.9 GB per minute at 120 Mbps. rewind sizes the buffer for the length you pick but never uses more than half the PC's RAM; if that cuts the length short, the overlay says how much it will actually hold.

   It takes focus like any window, so press Alt+P or Esc, or click back into the game, to close it.
4. Right-click the tray icon for the same actions, plus "Start with Windows" (a per-user Run entry; click again to remove it), "Edit settings file", "Open log" and "Exit". Double-click the icon to open the overlay.
5. **Updates.** About 30 s after startup and then once a day, rewind quietly checks GitHub for a new version (turn this off in Settings > Updates, or with `updates.check_automatically = false`). When one is out, the overlay header says "Update available", and Settings and the tray menu offer "Update to X.Y.Z". Nothing installs until you click it, and never during a recording. Updating restarts rewind, which clears the replay buffer. rewind must be in a folder your account can write to (not Program Files); it never asks for admin rights.
6. Settings live in `%APPDATA%\rewind\rewind.toml` (written with defaults on first run). Changes made in the overlay apply at once; edits to the file apply the next time rewind starts.
7. The log is at `%LOCALAPPDATA%\rewind\rewind.log`.

Play games in **borderless** or the default fullscreen (flip-model) mode. True exclusive fullscreen can't be captured without hooking the game, which rewind will never do.

To remove rewind: untick "Start with Windows", exit, then delete the folder, `%APPDATA%\rewind` and `%LOCALAPPDATA%\rewind`.

## Building

From macOS or Linux with [cargo-xwin](https://github.com/rust-cross/cargo-xwin):

    cargo xwin build --release --target x86_64-pc-windows-msvc
    # -> target/x86_64-pc-windows-msvc/release/rewind.exe

On Windows: `cargo build --release`.

Tests (any OS; the MP4 round-trip test needs `ffmpeg`/`ffprobe` on PATH):

    cargo test

The NVENC bindings in `src/platform/nvenc_sys.rs` are generated from `third_party/nvenc/nvEncodeAPI.h`. To regenerate them, run `scripts/gen-nvenc-bindings.sh`.

## Releases and updates

To publish a release:

1. Bump `version` in `Cargo.toml`, commit and push.
2. Run `scripts/release.sh notes.md` (or pass the notes as text: `scripts/release.sh "Fixes audio drift."`).

The script refuses if the tree is dirty, the commit isn't pushed, or the tag `v<version>` already exists. It runs the tests, builds `dist/rewind.exe`, signs it with the minisign key at `~/.config/rewind-release/rewind.key` (trusted comment `rewind <version>`), checks the signature against the public key in `src/update.rs`, writes `dist/latest.json`, and creates the GitHub release with all three files.

How a running rewind updates (`src/update.rs`, `src/platform/updater.rs`):

1. It fetches `https://github.com/NoahHendrickson/rewind/releases/latest/download/latest.json` over HTTPS (WinHTTP, User-Agent `rewind-updater/<version>`).
2. If that version is newer than its own, it offers the update. On your click it downloads `rewind.exe` (at most 50 MB) and checks it: the SHA-256 must match, the minisign signature must verify against the key built into rewind, and the signature's trusted comment must be exactly `rewind <version>`, so an old signed build can't pose as a new one. Only then is it written to `rewind.exe.new`.
3. It stops capture, renames the running `rewind.exe` to `rewind.exe.old`, moves `rewind.exe.new` into place, starts it with `--after-update`, and exits. The new version waits up to 10 s for the old one to exit, then deletes `rewind.exe.old`.
4. If any step fails, the renames are undone and the old version keeps running, with a notice. Every step is logged.

The overlay panel's font, Cinnabar Interface (a modified Geist), is embedded in the .exe from `third_party/fonts/` (the Regular, Medium and SemiBold static instances, about 300 KB). It is licensed under the SIL Open Font License 1.1; see `third_party/fonts/OFL.txt`. If it fails to load, the panel falls back to Segoe UI Variable Text, then Segoe UI.

## First run on the PC: what to check

These are the build plan's milestones M1 to M5. Do them in order, at the desktop first, then in a game's menus, then in real play.

1. **It starts.** The tray icon appears, and the log shows the GPU, "starting encoder WxH @ 120 fps ... AV1", "NVENC AV1: ... B-frame(s)" (no "using HEVC instead" warning) and "audio: system = ..." and "audio: mic = ..." naming the devices in use. A line "NVENC AV1: a ...-byte buffer ... regrouping" is fine; it records how the driver packs AV1 output.
2. **A desktop clip.** Move some windows around, then press Alt+F10. You should hear a beep, and a file should appear.
   - Check it with `ffprobe`: AV1 (`av01`) at native resolution and `avg_frame_rate=120/1`, `color_range=tv`, `color_primaries=bt709`, plus three AAC tracks named Mix, Game and Mic. `ffmpeg -v error -i clip.mp4 -f null -` should print nothing.
   - Check the colours look right. The encoder is told BT.709, so verify it.
   - The overlay's capture label should end in "· AV1".
3. **Audio sync.** Clap on camera or mic while a video plays; the clap should line up across tracks and with the picture.
4. **Never stops.** Keep recording through each of these, then save a clip that spans them all; it should play straight through:
   - alt-tab
   - Netflix in Chrome, then in Edge
   - a Discord stream
   - your password manager
   - the lock screen
5. **Game track.** In a borderless game, the Game track should contain only the game, with no Discord or browser.
6. **Cost.** Do the PresentMon comparison from the test plan: nothing recording, NVIDIA Instant Replay, then rewind.
7. **Recording.** Press Alt+F9, play for a few minutes with an alt-tab in the middle, then press Alt+F9 again. The file should play from start to end with all three tracks, and the replay buffer should keep working throughout.
8. **Overlay and the mouse.** In a game's menus, open and close Alt+P a few times, then check that aiming and mouse speed feel exactly the same as before (compare a 360-degree turn distance on the mousepad). The overlay never touches mouse settings, so any difference is a bug to report.
