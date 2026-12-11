# rewind

An always-on replay buffer and recorder for Windows and NVIDIA GPUs. It sits in the tray from login, keeps the last N seconds of your screen in a fixed-size file on the SSD (or in RAM, if you prefer), and saves them as an MP4 when you press a hotkey. It can also record full-length videos, and Alt+P opens a panel over whatever you're doing.

It is built to fix three problems with NVIDIA Instant Replay:

- **It never stops recording.** It captures the whole monitor through Windows' own screen capture API, so alt-tab, DRM video, Discord and password managers don't stop the buffer. Protected windows simply record as black.
- **Audio tracks for where the file goes.** Replay clips and recordings each have their own layout in Settings (**Clip audio** and **Recording audio**, or `audio.clip_tracks` and `audio.recording_tracks` in the settings file). Each offers the same four layouts, written in this order:

  | Layout | Tracks in the file | Setting value |
  |---|---|---|
  | One track | Mix | `one` (the default for clips) |
  | Two tracks | PC sound, Mic | `two` |
  | Three tracks | Game, PC sounds, Mic | `three` |
  | Mix + separate | Mix, Game, PC sounds, Mic | `mix_separate` (the default for recordings) |

  - **Mix** is everything the output plays plus your mic. **PC sound** is everything the output plays, without the mic. **Game** is only the foreground game (its process tree), and **PC sounds** is everything except the game. **Mic** is the mic alone.
  - YouTube, Discord and video players use only track 1, so every layout with a Mix puts it first: a recording posted unedited still sounds right. Editors import every track, and Clipster plays only Mix when a file has one.
  - Game and PC sounds use Windows 11 per-process audio capture, by process ID. It is device-independent, so they ignore the output picked in Settings. With no game detected, PC sounds holds everything.
  - Untested: if Wave Link (or a similar virtual mixer) routes the game through its own mixer, game sound can also land in PC sounds.
  - The replay buffer keeps only the Clip audio tracks, captured all the time. Tracks only recordings use, and any capture only they need (with the defaults: Game, PC sounds and Mic, and the two per-process captures), start with a recording and stop with it. They can begin a few tens of ms after the recording's first frame; they stay in sync, starting with that much silence. Settings files from 0.2.x (`mix_track`, `system_track` and so on) still load: a Two tracks setup carries over to Clip audio, and recordings get Mix + separate.
- **The buffer barely touches RAM.** By default it lives in one preallocated file on the SSD that loops in place, with only a small index in RAM (a few MB). If you'd rather not write to the SSD, `replay.storage = "memory"` keeps it all in RAM instead. See [Where the buffer lives](#where-the-buffer-lives).

Video is AV1 from NVENC by default, at native resolution and a constant frame rate (120 fps by default), at the bitrate you set. AV1 gives smaller files than HEVC at the same quality, and it plays everywhere on Windows 11 and in Discord. HEVC is still available (`video.codec = "hevc"`). On a GPU without AV1 encoding (anything before the RTX 40 series), rewind falls back to HEVC on its own and logs a warning. **10-bit color** (`video.ten_bit`) encodes with less banding in smooth or dark gradients. Capture is 8-bit SDR either way; HDR capture is not supported.

**Anti-cheat safety comes first.** [ANTICHEAT.md](ANTICHEAT.md) lists what rewind never does, and `tests/anticheat_guard.rs` enforces it. The main rules:
- No handles to game processes, no injection, no hooks.
- No input simulation, no admin rights, no drivers.
- No in-game overlay. The Alt+P panel is an ordinary window, like alt-tabbing to another app. It is never drawn into the game, never kept on top, and uses the normal Windows cursor.

## Status

Everything is written. The parts that don't need Windows are tested on macOS; the Windows parts compile but **have not run yet**.

| Part | State |
|---|---|
| Replay ring (GOP-aligned eviction, clip snapshot) | Unit-tested |
| SSD replay buffer (looping file, staging and writer thread, fallback to RAM, retry) | Unit-tested over a temp file and an in-memory store; clips streamed from it are byte-identical to RAM clips (tested against ffmpeg fixtures), and a save holds only its block cache |
| SSD buffer file on Windows (unbuffered I/O, preallocation, delete-on-close) | Compiles; untested |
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
| Tray, hotkeys, notifications (the second-monitor notice card), start-with-Windows | Compiles; untested |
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

   Saves and recordings are confirmed silently, with a small card in a corner of a monitor rewind isn't recording (and that has no fullscreen window): bottom left by default, or another corner or off under Settings > Screens > Saved notice. It never takes focus and disappears after a few seconds; click it to dismiss it sooner. With only one monitor, rewind confirms with a tray notification when nothing is fullscreen, and over a game it stays quiet: the clip appears in the overlay.
3. **The overlay (Alt+P)** is a panel centered on your primary monitor (or, under Settings > Screens, on the monitor you're using) with:
   - replay status, how much is buffered, and a Save clip button;
   - Start/Stop recording with the running time;
   - your recent clips with thumbnails (click to play; right-click to show in folder or delete to the Recycle Bin);
   - quick settings: bitrate, fps, where the replay buffer lives (SSD or Memory), 10-bit color, the audio tracks of clips and of recordings, the microphone and the output whose sound is recorded (each "Windows default" or a specific device), hotkeys (click one and press the new combo), and replay length (presets from 30 s to 10 min, or any custom length up to 30 min). Applying them restarts capture, which clears the buffer.

   The replay buffer's length costs space: about 0.9 GB per minute at 120 Mbps. On the SSD (the default) that space is a file and the RAM cost is a few MB; in Memory mode it is RAM, and rewind never uses more than half the PC's RAM, so if that cuts the length short the overlay says how much it will actually hold.

   It takes focus like any window, so press Alt+P or Esc, or click back into the game, to close it.
4. Right-click the tray icon for the same actions, plus "Start with Windows" (a per-user Run entry; click again to remove it), "Edit settings file", "Open log" and "Exit". Double-click the icon to open the overlay.
5. **Updates.** About 30 s after startup and then once a day, rewind quietly checks GitHub for a new version (turn this off in Settings > Updates, or with `updates.check_automatically = false`). When one is out, the overlay header says "Update available", and Settings and the tray menu offer "Update to X.Y.Z". Nothing installs until you click it, and never during a recording. Updating restarts rewind, which clears the replay buffer. rewind must be in a folder your account can write to (not Program Files); it never asks for admin rights.
6. Settings live in `%APPDATA%\rewind\rewind.toml` (written with defaults on first run). Changes made in the overlay apply at once; edits to the file apply the next time rewind starts.
7. The log is at `%LOCALAPPDATA%\rewind\rewind.log`.

## Where the buffer lives

`replay.storage` in Settings ("Replay buffer: SSD / Memory") or in `rewind.toml`:

- **SSD (`"disk"`, the default).** The buffer is one file, `%LOCALAPPDATA%\rewind\replay.buf`, created at capture start and used as a loop: new video overwrites the oldest in place.
  - Its size is the same formula as the automatic RAM limit, 1.25x the estimate plus 64 MB. The encoder never goes above the bitrate you set (busy scenes run at it, easy ones like the desktop use less), so the margin only covers the extra keyframe interval kept and audio. At the default 120 Mbps and 2 minutes, that is about a 2.4 GB file. There is no half-of-RAM cap, but rewind refuses to create the file (and uses RAM, with a notice) if it would leave less than 20 GB, or 10% of the drive, free.
  - RAM use is the packet index (about 40 bytes per packet, roughly 1.3 MB for 2 minutes at 120 fps) plus a 1 MB staging block and a couple of spare blocks: about 5 MB at the defaults. If the SSD is briefly slow, up to 32 MB more queues while it catches up.
  - Writes are whole 1 MB blocks, unbuffered (they bypass the Windows file cache, so the buffer doesn't come back as cached RAM). The file is deleted when rewind closes it, crash or not; a leftover from a power cut is deleted at the next start.
  - It writes continuously while the buffer runs: at most 15 MB/s, or 54 GB an hour, at 120 Mbps, and less on easy scenes like the desktop. Settings shows "Replay buffer: SSD (2.4 GB file) · X written today, Y this session", and the log has a summary every hour. Pausing the replay stops the writes.
  - Saving a clip reads it back from the file on the save's own thread, through a second handle, so capture never waits. It streams the clip straight into the MP4 through a cache of a few 1 MB blocks (8 MB, up to 32 MB at very high bitrates), so a save adds only that much RAM however long the clip. Saving from Memory writes straight from the buffer, without a second copy.
- **Memory (`"memory"`).** Everything in RAM, as before 0.2.0: nothing is written to the SSD until you save. `replay.max_ram_mb` caps it (0 = automatic, never more than half the RAM).

The SSD can never stop the buffer. If a write or read fails, the disk fills up, or the SSD falls more than 32 MB behind, rewind moves the buffer to RAM at the RAM limit, logs why, and shows a notice (in the overlay and as a tray notification). The stream carries on; only the history from before the switch is lost. Every minute it tries the SSD again; when the file works, it fills alongside the RAM buffer and takes over once it holds the full replay length, so switching back loses nothing. Applying settings or restarting rewind also starts on the SSD again.

Play games in **borderless** or the default fullscreen (flip-model) mode. True exclusive fullscreen can't be captured without hooking the game, which rewind will never do.

To remove rewind: untick "Start with Windows", exit, then delete the folder, `%APPDATA%\rewind` and `%LOCALAPPDATA%\rewind`.

## Staying out of the game's way

- **Capture asks for no more frames than it records.** Windows hands over a frame every time the screen updates, up to the monitor's refresh rate. On a monitor at least twice as fast as the recording (240 Hz and 120 fps, say), rewind asks Windows 11 24H2 for at most one frame per recorded frame, so the compositor stops copying frames that would be thrown away. If rewind's encoder timer lines up with the frame arrivals and starts missing frames, it moves its timer half a frame. If frames still go missing, which happens with variable refresh (G-Sync) while a game runs between the recording rate and the refresh rate, it takes every frame again for the rest of the session. The log says which of these happened (`capture:` lines).
- **Chores run in background mode.** Saving clips, update checks and downloads, and re-creating the SSD buffer run at Windows' background priority: low CPU, disk and memory priority. Writing a recording runs one step below normal. Capture, encoding and audio stay at normal priority, so frames are never dropped.

Measured in Destiny 2 with v0.1.0 (PresentMon, 1440p, 120 fps AV1, NVIDIA Instant Replay also running): average and 1% low frame rates with rewind on and off were within run-to-run noise. rewind used about 14 points of the video encoder, about 6 points of GPU, and 5-7% of one CPU core.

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

1. **It starts.** The tray icon appears, and the log shows "replay buffer: 120 s on the SSD, ... MB file ... RAM overhead about 5 MB", the GPU, "starting encoder WxH @ 120 fps ... AV1", "NVENC AV1: ... B-frame(s)" (no "using HEVC instead" warning) and "audio: system = ..." and "audio: mic = ..." naming the devices in use. A line "NVENC AV1: a ...-byte buffer ... regrouping" is fine; it records how the driver packs AV1 output.
2. **A desktop clip.** Move some windows around, then press Alt+F10. You should hear a beep, and a file should appear.
   - Check it with `ffprobe`: AV1 (`av01`) at native resolution and `avg_frame_rate=120/1`, `color_range=tv`, `color_primaries=bt709`, plus one AAC track named Mix (with the default Clip audio). A recording has Mix, Game, PC sounds and Mic, in that order, with only Mix enabled. `ffmpeg -v error -i clip.mp4 -f null -` should print nothing.
   - Check the colours look right. The encoder is told BT.709, so verify it.
   - The overlay's capture label should end in "· AV1".
3. **Audio sync.** Clap on camera or mic while a video plays; the clap should line up across tracks and with the picture.
4. **Never stops.** Keep recording through each of these, then save a clip that spans them all; it should play straight through:
   - alt-tab
   - Netflix in Chrome, then in Edge
   - a Discord stream
   - your password manager
   - the lock screen
5. **Game and PC sounds tracks.** Record in a borderless game with Discord or a browser playing: the Game track should contain only the game, and PC sounds everything but the game. Switch to another game during the recording; both should follow it.
6. **Cost.** Do the PresentMon comparison from the test plan: nothing recording, NVIDIA Instant Replay, then rewind. Once a minute the log has `nvenc: lock wait avg X ms, max Y ms over N outputs`: how long the video thread waits for each encoded frame, which decides whether NVENC's async mode is worth adding.
7. **Recording.** Press Alt+F9, play for a few minutes with an alt-tab in the middle, then press Alt+F9 again. The file should play from start to end with its audio, and the replay buffer should keep working throughout.
8. **Overlay and the mouse.** In a game's menus, open and close Alt+P a few times, then check that aiming and mouse speed feel exactly the same as before (compare a 360-degree turn distance on the mousepad). The overlay never touches mouse settings, so any difference is a bug to report.
