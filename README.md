# Reverie

Reverie was called glean until 0.5.0, and rewind before 0.4.0.

An always-on replay buffer and recorder for Windows and NVIDIA GPUs. It sits in the tray from login, keeps the last N seconds of your screen in a fixed-size file on the SSD (or in RAM, if you prefer), and saves them as an MP4 when you press a hotkey. It can also record full-length videos, and Alt+O opens a panel over whatever you're doing.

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

Video is AV1 from NVENC by default, at native resolution and a constant frame rate (120 fps by default), with a maximum bitrate that Auto picks for the resolution and frame rate unless you set one. AV1's files were about the size of HEVC's at the same quality, and smaller than H.264's (measured below), and AV1 plays on Windows 11 and in Discord. Two other codecs can be picked in Settings or set as `video.codec`:

- **H.264** (`"h264"`): plays most widely: in Windows' own player and in Discord with nothing to install, and on most older PCs and phones (see the level notes below). Its files are the largest: about a fifth bigger than AV1's at the same quality on the scene measured below.
- **HEVC** (`"hevc"`): files about the size of AV1's, but Windows plays HEVC only with HEVC Video Extensions (paid in the Microsoft Store, unless the PC maker included them), so a clip may not open on someone else's PC or in Discord.

On a GPU without AV1 encoding (anything before the RTX 40 series), Reverie records HEVC instead of AV1 on its own, as up to 0.5.2, logs a warning, and Settings shows "encoding HEVC" beside the resolution. If HEVC can't start either, it records H.264. To get clips that play without the HEVC add-on on such a GPU, pick H.264 in Settings. H.264 chosen records H.264, except past the GPU's H.264 encoder size limit (4096x4096 on an RTX 5090, as the encoder reports it; a 5120x1440 super-ultrawide is past it), where it records HEVC. HEVC chosen in Settings stays HEVC. Video is 8-bit SDR, like NVIDIA's own SDR capture; HDR capture is not supported.

H.264 is written as High profile, 8-bit 4:2:0, the form H.264 players commonly decode. NVENC picks the level from the size, frame rate and maximum bitrate: on an RTX 5090 that was 5.0 at 1080p60, 5.1 at 1080p120 and 5.2 at 1440p120, 1440p144 and 4K60 with Auto's maximum, which hardware decoders from the last decade generally take. A maximum of 400 Mbps, or 4K at 120 fps, makes it level 6.1, which some hardware decoders refuse; a player then decodes it in software, if it can keep up. Neither has been checked on other hardware.

For AV1 at 120 fps or more with at least one bit per three pixels per frame (for example, 1440p120 at 150 Mbps), Reverie uses NVENC P3 HQ without B-frames and reads output five ticks later so capture doesn't have to wait for a group of frames. This favors smoother motion over some fine texture detail at the same bitrate. A single encoder above 4K100 throughput always uses P4 HQ instead. Other recordings use P5 HQ, which Reverie also retries if P3 initialization fails. The startup log shows the preset and B-frame count.

The maximum bitrate (`video.max_mbps`, "Max" in Settings) is the ceiling every mode stays under. By default Reverie holds a constant quality and spends only what the scene needs, up to that maximum. Settings offers four quality options:

- **Normal**: everyday clips, the smallest files. AV1 level 25 (HEVC 20, H.264 18). Picked from offline re-encodes, not yet watched in play (see below).
- **High** (the default): clean in fast action, smaller files. AV1 level 20 (HEVC 16, H.264 15).
- **Ultra**: between High and Insane, larger files. AV1 level 17 (HEVC 14, H.264 14). Picked from offline re-encodes, not yet watched in play (see below).
- **Insane**: finest detail for editing, the largest files. AV1 level 15 (HEVC 12, H.264 12).

Insane was called Ultra until Ultra became level 17. A settings file saved with Ultra holds AV1 15 (HEVC or H.264 12), so it keeps the same picture and now shows Insane; nothing needs changing. A file set by hand to AV1 17 (HEVC or H.264 14) showed Custom and now shows Ultra. In the measurements below, "Ultra" at level 15 is today's Insane.

Each option in the Quality list shows an estimate of how big a clip of your replay length gets in a busy game, at your resolution, frame rate and maximum bitrate ("est. 2.1 GB per 1 min 30 s clip"). Quieter scenes make much smaller clips. A custom setting gets no estimate.

Measured in Destiny at 1440p120 AV1 with a 300 Mbps maximum on an RTX 5090: High ran fights at 180-192 Mbps with an average AV1 quantizer index of 40-43 (lower is finer), where NVIDIA Instant Replay at about the same bitrate came to 47-56. Level 15 (then Ultra, now Insane) came to index 28 at 285 Mbps, at the maximum for most of a fight. Recorded at once on the same frames, flat at 150 Mbps (index 49) and level 15 (index 25) couldn't be told apart by eye on the hardest 15 s, so High is the default and Insane is for people who want the finest picture.

H.264's levels were measured to match: on an RTX 5090 at 1440p120 with a 300 Mbps maximum, each codec encoded the benchmark's recorded scene (one synthetic scene), and its picture was compared with the frames it was given over a busy and a calm two-second stretch. H.264 15 was the coarsest level at least as fine as both AV1 20 and HEVC 16 on both (luma PSNR 42.3 dB busy and 48.4 calm, against 42.1 and 47.9 for AV1 and 42.0 and 47.4 for HEVC), at 275 and 126 Mbps against AV1's 222 and 109. H.264 12 matched level 15 (then Ultra, now Insane) the same way (45.1 and 50.4 dB, against AV1 15's 44.7 and 50.0) at 354 and 180 Mbps against 294 and 161. So H.264 costs about 12-24% more than AV1 for the same picture there. Busy H.264 at level 12 wants more than 300 Mbps, and in a long busy scene the maximum holds it to 300. Going by the levels either side (H.264 13 came to 44.1 dB at 328 Mbps, 15 to 42.3 at 275), that should land between High and AV1's level 15; it hasn't been measured directly. Auto's maximum stays the same for H.264: above 300 Mbps at 1440p120 the stream would need level 6.1 (see above).

Normal was not recorded live. Its level comes from re-encoding two 90 s Destiny clips recorded at level 15 (then Ultra), offline, with NVENC set up as Reverie sets it at 1440p120. Re-encoded the same way, level 20 came to 187-189 Mbps and level 15 to 277-278 Mbps, close to the live figures. Level 25 came to about 0.62 of level 20's bitrate, about 115 Mbps. Scored against the level 15 clips on every second frame, its fifth-percentile VMAF was 98.3 and 98.8. Normal's HEVC level hasn't been checked in Destiny. The size estimates use the AV1 figures for HEVC too; that is an assumption. Normal's H.264 level was picked the same way: the two clips re-encoded with H.264 set up as Reverie sets it, scored the same, and the coarsest level at least as fine as AV1 25 on luma PSNR (mean and fifth percentile) in both, the rule H.264's High and Insane follow. That is 18 (45.4 and 45.5 dB mean against AV1 25's 44.9 and 45.2), at 170-172 Mbps, 0.70 of H.264 15's 243-245 Mbps. H.264 19 would save as much over High as AV1's Normal does (0.62), but scored a little under AV1 25. In these clips H.264 15 came to 1.3 times AV1 20's bitrate, more than the fifth more the estimates use; H.264's Normal estimate is High's times 0.70.

Ultra (level 17) was not recorded live either. It is the owner's pick from the same two clips re-encoded at level 17: 245 Mbps each, 1.30 times level 20's 187-189 there, about 551 GB for five hours of those fights, so its size estimate uses 245 Mbps. Over each clip's busiest 12 seconds its mean luma PSNR was 2.5-2.6 dB above level 20's and about 1 dB under level 15's. In 100% and 200% crops of three frames, no level could be told from another by eye. Its HEVC level, 14, is AV1's moved along the scales, as for the others, not measured. The two clips were gone from the PC before Ultra's H.264 level was measured, so AV1 17 and H.264 12-15 were re-encoded from 60 s of another Destiny clip (NVIDIA Instant Replay, AV1 1440p120 at about 300 Mbps), busier than the first two: AV1 17 ran at 270 Mbps there. No tested H.264 level reached AV1 17's luma PSNR: 13 and 12 averaged about 301 Mbps, at the 300 Mbps maximum, and scored alike (45.8 dB mean, against AV1 17's 47.3). H.264 14 was the finest tested level averaging under the maximum (296 Mbps), at 1.11 times H.264 15's bitrate for 0.7 dB more, so Ultra in H.264 is 14, a step between High and Insane, and its estimate is H.264 High's times 1.11. One clip, scores only.

The maximum is **Auto** by default: it follows the resolution being captured and the frame rate, starting from the tested 300 Mbps at 1440p120. Video needs more bits per pixel as resolution and frame rate drop, so Auto scales by pixels per second to the power 0.75 (a rule of thumb, not a measurement), rounded to the nearest 10 Mbps within 20-400 Mbps: for example 120 Mbps at 1080p60, 190 at 1080p120, 180 at 1440p60, 300 at 1440p120, 340 at 1440p144 and 400 at 1440p240 or 4K120. Every codec gets the same figure; the live Destiny measurements cover AV1 only. The clip size estimates in the Quality list and its info button use the same curve, for the codec being recorded (the one set in Settings, or H.264 when a card without AV1 falls back to it). For H.264 they are a fifth higher than AV1's for High and Insane (from the measurement above), and Normal's and Ultra's are H.264 High's times their measured ratio to it (see above). Settings shows what Auto picked ("Max: Auto (300 Mbps)"), or offers a fixed 100, 150, 200, 300 or 400 Mbps; any number from 1 to 1000 can be set by hand as `video.max_mbps`. The replay buffer is sized for the maximum before capture starts, from the monitor's display mode; if the resolution then changes to one Auto picks another maximum for, capture restarts with it, as for a maximum changed in Settings (waiting for a recording or a clip save to finish). The startup log line says `(auto)` when Auto picked the maximum. In flat and peak modes, the average follows the resolved maximum the same way (peak's average is half of it unless set).

Up to 0.4.6 the setting was `video.bitrate_mbps`, always written, 120 by default. Such a file still loads: 120 becomes Auto, and any other number stays as a fixed maximum, saved from then on as `max_mbps` (a fixed 120 chosen later stays fixed). glean 0.4.6 and earlier refuse a file with `max_mbps` on a downgrade, the same way as below; with Auto, nothing is written for it.

How the bitrate moves under the maximum is `video.rate_control` in `reverie.toml`. Picking Normal, High, Ultra or Insane writes `rate_control = "quality"` (the default, so it isn't written out) and the level for the codec in use; a codec change keeps the option. Other modes and levels are set by hand in `reverie.toml`, and Settings shows them as "Custom" without changing them:

- `"quality"` (the default): holds a constant quality, `video.quality` (1-63 for AV1, 1-51 for HEVC and H.264, lower is finer; unset means High), and spends only what the scene needs, up to the maximum.
- `"flat"` (how 0.4.3 and earlier work): busy scenes run at the maximum, easy ones like the desktop use less.
- `"peak"`: averages `video.average_mbps` (half the ceiling unless set; one above the ceiling, say after lowering it, runs at the ceiling, where peak is the same as flat, and comes back when the ceiling is raised) and climbs toward the ceiling in hard scenes. NVENC keeps the average over the whole stream, not over a few seconds: after easy scenes it spends what they saved, at up to the ceiling, then settles back to the average while the scene stays hard.

A settings file with any of `rate_control`, `quality` or `average_mbps` is refused by glean 0.4.3 and earlier on a downgrade: they set the file aside as `glean.toml.bad` and start with every setting at its default. A file that was never changed from the defaults doesn't contain them; picking Normal, High, Ultra or Insane in Settings writes `quality`.

On a synthetic scene, measured on an RTX 5090 at 1440p120 with a 300 Mbps maximum: 4 s of a still picture, then 4 s of full-screen moving fine detail (harder than a game; flat needs all of 300 Mbps for it), each measured without its first second:

| Mode | Still | Hard | Worst single second |
|---|---|---|---|
| AV1 flat | 0.0 Mbps | 300 Mbps | 309 Mbps |
| AV1 peak, average 150 | 0.0 | 294 | 309 |
| AV1 quality 15 / 20 / 25 / 30 / 40 | 0.0-0.1 | 297 / 205 / 141 / 100 / 47 | 309 / 217 / 151 / 106 / 51 |
| HEVC flat / peak 150 / quality 20 | 0.3 | 303 / 295 / 149 | 347 / 319 / 161 |
| H.264 flat / peak 150 | 0.6 | 324 / 288 | 477 / 454 |
| H.264 quality 12 / 15 / 20 / 30 | 0.6 | 319 / 338 / 230 / 111 | 492 / 440 / 282 / 120 |

Peak stays near the ceiling for about as long as the still picture saved, then settles: on a 20 s hard stretch it ran at 290-310 Mbps for 4 s, then came down to about 150 Mbps within another 4 s and stayed there.

These are one GPU's results on one synthetic scene, not guarantees. With AV1 and HEVC, no second went more than about 15% over the ceiling. H.264 spends what the still picture saved in the encoder's one-second buffer right after the cut: up to 64% over for one second and 21% over the four hard seconds, within what that buffer allows (a stretch of any length takes at most one second's worth more than the ceiling; H.264 took 0.85 s). Over a replay of five seconds or more, that stays inside the replay buffer's 25% margin, so the buffer sized for the ceiling held every mode. If a burst ever does outrun the margin, the buffer drops its oldest history early: a clip reaches back less far, and nothing it holds is damaged. In the variable modes, the replay length and size estimates are for running at the ceiling: the buffer usually holds more, though it drops history a whole keyframe interval (a second) at a time, so it can briefly hold up to about a second less. The health line in the log shows the bitrate actually encoded each minute.

**Anti-cheat safety comes first.** [ANTICHEAT.md](ANTICHEAT.md) lists what Reverie never does, and `tests/anticheat_guard.rs` enforces it. The main rules:
- No handles to game processes, no injection, no hooks.
- No input simulation, no admin rights, no drivers.
- No in-game overlay. The Alt+O panel is an ordinary window, like alt-tabbing to another app. It is never drawn into the game, never kept on top, and uses the normal Windows cursor.

## Status

Reverie has run on the target PC (Windows 11, RTX 5090) since 0.3.3. The table says what has been checked there and what is only tested on macOS.

| Part | State |
|---|---|
| Monitor capture (Windows.Graphics.Capture), NVENC AV1 encode, bitrate ceiling | Checked on the PC: 1440p at 120 fps, 112.8 Mbps in game with a 120 Mbps setting, every frame delivered |
| Replay buffer on the SSD (looping file, fallback to RAM, retry) | Checked on the PC (no fallback); unit-tested over a temp file and an in-memory store, and clips from it are byte-identical to RAM clips |
| Audio: Mix clips; recordings with Mix, Game, PC sounds and Mic | Checked on the PC: every track present and none silent |
| Full-length recording (streamed MP4, any length) | Checked on the PC; the writer is tested against ffmpeg |
| Overlay, tray, hotkeys, the "Clip saved" card | Checked on the PC (the card appears on the second monitor) |
| Self-update | Checked on the PC: updated in the app from 0.2.1 to 0.3.3. The signature checks are unit-tested |
| MP4 writer, HEVC, AV1 and H.264 (B-frames, edit lists, several AAC tracks) | Tested against ffmpeg: decoded frames and samples match the source exactly |
| NVENC H.264 encode, and the fallback for a GPU without AV1 | Checked on the PC (RTX 5090): encoded, decoded by ffmpeg and checked frame by frame, and a capture past the H.264 size limit records HEVC. The order AV1, then HEVC, then H.264 is unit-tested. Not yet run on a GPU without AV1, such as an RTX 20 or 30 series card |
| Audio timeline (gap fill, overlap trim, drift correction, shared grid) | Unit-tested |
| Settings file and hotkey parsing | Unit-tested |
| Anti-cheat API guard | Test passes |
| Card corner (0.3.4), overlay on the primary monitor (0.3.5) | Not yet checked on the PC |
| Self-monitoring (0.3.6): capture restart when the monitor goes away, the watchdog, restart after a crash, the health line, the warning tray icon | Compiles; not yet checked on the PC |
| Recordings cut short by a crash or a full drive (0.3.6) | Recovery tested against ffmpeg on macOS; the Windows side compiles, not yet checked on the PC |
| Not yet checked on the PC | Audio sync (the clap test), the "Never stops" list in step 4 below, monitor sleep and wake, the PresentMon comparison with NVIDIA |
| First-run setup (after 0.6.0): install to `%LOCALAPPDATA%\Programs\Reverie`, Start menu and Installed apps entries, a second start opening the overlay, uninstall | Checked on the PC with a release build: a copy updated in place (`--after-update`) adds itself to the Start menu, where Windows' Start apps list shows it; opening the Start menu entry while it runs opens the overlay; a downloaded copy starts the recorded one; the installed copy's first start (`--after-install`) opens the overlay; Uninstall from the Installed apps entry, with Reverie running, removes everything but the owner's own "Start with Windows" entry; a new copy opened while 0.6.0 runs shows the message box. Not checked on the PC: the new-user install itself (writing the copy and turning on "Start with Windows" need an account with no Reverie settings), which is tested against temporary folders and test registry keys; and the download warnings |
| HDR | Not started |

## Using it

1. **Installing.** Download `reverie.exe` and open it. That's all: it installs itself, with no admin rights and nothing to click.
   - It copies itself to `%LOCALAPPDATA%\Programs\Reverie\reverie.exe`, starts from there and closes the copy you opened. You can delete the download afterwards.
   - The installed copy adds Reverie to the Start menu (search for "Reverie" to open it) and to Settings > Apps > Installed apps, turns on "Start with Windows" (switch it off in the tray menu or the overlay's settings menu; Reverie stays in the Start menu), opens the overlay, and says "Reverie is installed". "Start with Windows" stays off if glean's own entry is still there, so the two don't both start at sign-in.
   - Reverie's logo appears in the tray, white on a dark taskbar and dark on a light one (amber while something needs attention). Windows may put it under the ^ arrow by the clock.
   - Opening Reverie while it runs, from the Start menu or any copy of `reverie.exe`, opens the overlay. While a version from before this (0.6.0 or earlier) runs, it can't be asked to, so a message box says Reverie is already running and where its icon is. A copy that isn't the installed one never installs a second time and never replaces the installed one, even if it is newer: it starts the installed Reverie instead. If the installed Reverie was already running and the copy you opened is newer, it checks for the update at once, so the overlay offers it; otherwise it finds the update with its usual check, 30 s after it starts (if automatic checks are on). With nothing recorded (see below), a copy already in `%LOCALAPPDATA%\Programs\Reverie` is the one started, and is never written over. If the installed Reverie, or the copy "Start with Windows" runs, is in a folder your account can't change, it can't update itself, so the copy you opened takes its place instead, and "Start with Windows" moves to it: that is how to follow the update message's advice to download the new version or move `reverie.exe` to a folder you own.
   - Copies of 0.6.0 and earlier stay where they are. When one updates itself, it adds itself to the Start menu and Installed apps where it is ("Reverie is in the Start menu"), and leaves "Start with Windows" as it was. The same goes for a copy that finds Reverie's settings already there (`%APPDATA%\reverie\reverie.toml`) when it's opened, unless "Start with Windows" names another copy that exists: that one starts instead.
   - Each time Reverie starts, it puts its Start menu entry back if it's gone and points it at the copy that runs, so there is one entry. If you move Reverie's folder and start it from the new place, the Start menu entry, the Installed apps entry and "Start with Windows" follow it.
   - If installing fails partway, or the installed copy doesn't start, Reverie deletes that copy, runs from where you opened it and says what went wrong; the log has the details. Its next start adds that copy to the Start menu where it is.
   - If another app already has a Start menu entry called `Reverie.lnk`, Reverie leaves it alone and says so once; Reverie then isn't in the Start menu. A shortcut to an exe whose name starts with "reverie" (as a browser may rename a download, `reverie (1).exe`) is taken to be Reverie's.
   - Where it all is: the record of which copy is Reverie's is `HKEY_CURRENT_USER\Software\Reverie` (`Exe`), the Installed apps entry is `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Uninstall\Reverie`, and the Start menu entry is `Reverie.lnk` in `%APPDATA%\Microsoft\Windows\Start Menu\Programs`.
2. The hotkeys:

   | Key | Does |
   |---|---|
   | **Alt+F10** | Save the last minute (or the length you set) to `Videos\Reverie\` |
   | **Alt+F9** | Start or stop a full-length recording |
   | **Alt+O** | Open or close the overlay |

   If NVIDIA's overlay still owns one of these, Reverie shows a notification; change it in Settings.

   Saves and recordings are confirmed with a short, quiet chime (two or three soft marimba notes) and a small card in a corner of a monitor Reverie isn't recording (and that has no fullscreen window): bottom left by default, or another corner or off under Settings > Screens and sound > Saved notice. It never takes focus and disappears after a few seconds; click it to dismiss it sooner. The Saved notice setting applies to every card Reverie shows, not only "Clip saved": with it off, finished saves and other notices become tray notifications, shown only when the window in front isn't fullscreen ("Saving clip" is left out). With only one monitor, Reverie confirms with a tray notification when nothing is fullscreen, and over a game only the chime plays: the clip appears in the overlay. A clip's chime plays as the save starts, about half a second after you press the hotkey and before the file is written (if the save then fails, a second, falling sound follows); a recording's plays once its file is written. Neither is in the file it confirms, but the PC sound tracks of a later clip or of a running recording can pick it up. Set its volume under Settings > Screens and sound > Chime volume: the clip chime plays at the new level when you let go, and Test plays it again. 67% (the default) plays it as designed, 100% is 12 dB louder, and 0 is off (`notice.volume` in the settings file). The speaker button before the slider turns the chime off in one click and back on with another, keeping the volume (`notice.sound` in the settings file).
3. **The overlay (Alt+O)** is a panel centered on your primary monitor (or, under Settings > Screens and sound, on the monitor you're using) with:
   - a header with a pause/resume button for the replay buffer, its status and how much is buffered, and the game Reverie detected;
   - a Save clip button;
   - Start/Stop recording with the running time;
   - your recent clips with thumbnails (click to play; right-click to show in folder or delete to the Recycle Bin);
   - a settings menu (the gear beside the close button) with a "Start with Windows" checkbox (it changes at once and the menu stays open), then, below a divider, the clips folder and one updates row: "Check for updates", which turns into "Update to X.Y.Z" in place when a check finds a new version;
   - quick settings: Quality (the frame rate, Normal, High, Ultra or Insane with each one's estimated clip size, and the maximum bitrate, Auto by default, in one row; hover the info button at its end for what each option does, about how big a busy game's clips get, and what Auto does), the codec (AV1, HEVC or H.264, beside the resolution being captured), the replay buffer (its length, 1 minute by default: step it with - and +, or click it and type any length up to 30 min, like 3:30 or 90s; and where it lives, SSD or Memory; hover the info button to see its size and how much it has written), the audio tracks of clips and of recordings, the microphone and the output whose sound is recorded (each "Windows default" or a specific device), hotkeys (click one and press the new combo), which monitor the overlay and the "Clip saved" card use, and the chime (mute, volume and Test). Changes save on their own a moment after you make them ("Saved" shows beside the tabs); capture settings (video, audio, the replay buffer) restart capture when they save, which clears the buffer. During a recording, or while a clip is being saved, that restart waits until it's done ("Saved. Applies when the recording stops."), so a settings change never ends a recording. Hotkeys, the clips folder, the notice and overlay settings and the update settings apply without a restart.

   The replay buffer's length costs space: about 0.9 GB per minute for each 120 Mbps of maximum bitrate, so about 2.25 GB per minute at Auto's 300 Mbps for 1440p120 (up to that in the variable rate-control modes, which size it for the ceiling). On the SSD (the default) that space is a file and the RAM cost is a few MB; in Memory mode it is RAM, and Reverie never uses more than half the PC's RAM, so if that cuts the length short the overlay says how much it will actually hold.

   It takes focus like any window, so press Alt+O or Esc, or click back into the game, to close it.
4. Right-click the tray icon for the same actions, plus "Start with Windows" (a per-user Run entry, on from a new install; click again to remove it; replay is on from the moment Reverie starts), "Edit settings file", "Open log" and "Exit". Double-click the icon to open the overlay.
5. **Updates.** About 30 s after startup and then once a day, Reverie quietly checks GitHub for a new version (to turn this off, set `updates.check_automatically = false` in the settings file). When one is out, the overlay header shows a blue download button beside the bug button (hover it for the version, click it to install), the updates row in the overlay's settings menu reads "Update to X.Y.Z" instead of "Check for updates", and the tray menu offers it too. A check you start from the menu keeps the menu open, so the result shows where you clicked; for half a second after the row changes, clicks on it are ignored, so a double-click on "Check for updates" can't start an install. If an install fails, the row says why and turns back into "Check for updates", which fetches fresh release details (and finds a newer version, if one is out) before you try again. Nothing installs until you click it, and never during a recording (the header and the menu say "stop recording first"). Updating restarts Reverie, which clears the replay buffer. The update replaces `reverie.exe` where it is, so the Start menu entry and "Start with Windows" keep working. Reverie must be in a folder your account can write to (not Program Files; the install folder, `%LOCALAPPDATA%\Programs\Reverie`, is); it never asks for admin rights.
6. Settings live in `%APPDATA%\reverie\reverie.toml` (written with defaults on first run). Changes made in the overlay apply at once; edits to the file apply the next time Reverie starts.
7. The log is at `%LOCALAPPDATA%\reverie\reverie.log`.

## When something goes wrong

Reverie watches itself, so a failure shows up in the tray instead of in a clip you needed.

- **The tray icon turns amber** while something is wrong, and its tooltip and the overlay say what: capture restarting or not started, audio off, the buffer in RAM instead of on the SSD, a chosen audio device missing, or a hotkey taken by another app. It goes back to normal by itself once the problem clears. Nothing pops up for these.
- **Capture restarts on its own.** If the recorded monitor goes away (powered off, unplugged, a display mode change), or the GPU or driver resets, capture starts again every 2 seconds until it works. If another monitor stood in as the primary meanwhile, capture moves back to the right one within 2 seconds of it returning. The replay buffer starts over from then.
- **A crashed thread is restarted.** If the video or audio thread crashes, Reverie restarts capture within a few seconds and says so with a card. If it crashes again within 10 minutes, Reverie tries once a minute instead, without more cards, and the tray icon shows capture is down. If Reverie itself crashes, it starts again, and so does Windows after a hard crash or a hang (`RegisterApplicationRestart`). Neither happens if it crashed within a minute of starting, so a crash at startup can't loop. Crashes are logged with a backtrace.
- **A recording survives a crash or a power cut.** While recording, Reverie keeps a small journal next to the file (`<name>.mp4.journal`) with each sample's place in it, updated every second. If the recording never finishes, Reverie makes it playable at the next start, up to the last second or so it wrote, and says so with a card. A recording that hits a write error is saved the same way right away.
- **A recording stops before the drive fills up.** A recording needs at least 5 GB free on the clips folder's drive to start, and it stops and saves itself if free space falls below 2 GB, with a card saying why.
- **A recording stops if the drive can't keep up.** Video and audio waiting to be written to a recording are capped (16,384 packets, over a minute at 120 fps). If the drive falls that far behind, the recording stops and saves what it has, with a card saying why, instead of filling RAM. The replay buffer carries on.
- **Stuck capture and GPU resets show up.** If the video loop stops running for 5 seconds, the tray icon and overlay say capture is stuck. A GPU or driver reset (TDR) is caught within 2 seconds and capture restarts.
- **Audio after sleep.** When the PC wakes from sleep, or the audio thread was held up, Reverie skips the audio it missed instead of filling the gap with minutes of silence, and logs how much it skipped. A gap in the audio itself is never filled with more than a second of silence.
- **A broken settings file doesn't stop Reverie.** If `reverie.toml` can't be read, Reverie moves it to `reverie.toml.bad`, starts with the default settings, and says so with a card. Settings also refuses hotkeys that would fire while typing (a letter without a modifier) or close windows (Alt+F4), and a clips folder that isn't a full path.
- **A missing clips folder doesn't stop Reverie.** If the clips folder is on a drive that isn't there yet, the replay buffer still starts, a card says saves will fail, and each save or recording tries to create the folder again. If Reverie can't start at all, the log says why.
- **Files are never overwritten.** A clip or recording that would get the name of an existing file gets " (2)", " (3)" and so on, and so does a recovered recording.
- **Deleting a clip from the overlay sends it to the Recycle Bin.** If it can't (a network drive, or a full bin), Windows asks before deleting it for good.
- **The log has a health line once a minute**: how many frames were new, repeated, late or skipped, the video bitrate actually encoded, encoder and capture restarts, audio buffers that arrived too late, clock drift corrections and lost audio captures, and where the buffer is. For example: `health: video 7200 ticks (6950 new frames, 250 repeats, 0 late, 0 skips), 112.8 Mbps encoded, 0 encoder starts, 0 pipeline restarts; audio 0 late buffers, 12 drift fixes, 0 captures lost; buffer on the SSD (2316 MB file)`.

## Where the buffer lives

`replay.storage` in Settings ("Replay buffer: SSD / Memory") or in `reverie.toml`:

- **SSD (`"disk"`, the default).** The buffer is one file, `%LOCALAPPDATA%\reverie\replay.buf`, created at capture start and used as a loop: new video overwrites the oldest in place.
  - Its size is the same formula as the automatic RAM limit, 1.25x the estimate plus 64 MB. The encoder holds to the bitrate you set as a ceiling in every rate-control mode (in one GPU's tests a single second ran up to about 15% over on a cut to a hard scene with AV1 and HEVC, and up to 64% over with H.264, which spends what an easy stretch saved in the encoder's one-second buffer, so no stretch takes more than one second's worth over the ceiling; in "flat" mode busy scenes run at the ceiling, and in the default quality mode most scenes use less), so the margin mainly covers the extra keyframe interval kept and audio. A burst that outran it would cost the oldest history early, not corrupt the buffer. At 120 Mbps and 1 minute, that is about a 1.2 GB file (2.4 GB for 2 minutes); at Auto's 300 Mbps for 1440p120, about 2.9 GB (5.7 GB for 2 minutes). There is no half-of-RAM cap, but Reverie refuses to create the file (and uses RAM, with a notice) if it would leave less than 20 GB, or 10% of the drive, free.
  - RAM use is the packet index (about 40 bytes per packet, roughly 0.7 MB for a minute at 120 fps) plus a 1 MB staging block and a couple of spare blocks: about 5 MB at the defaults. If the SSD is briefly slow, up to 32 MB more queues while it catches up.
  - Writes are whole 1 MB blocks, unbuffered (they bypass the Windows file cache, so the buffer doesn't come back as cached RAM). The file is deleted when Reverie closes it, crash or not; a leftover from a power cut is deleted at the next start.
  - It writes continuously while the buffer runs: at most the maximum bitrate, so 15 MB/s, or 54 GB an hour, at 120 Mbps (37.5 MB/s at 300 Mbps), and less on easy scenes like the desktop. Settings shows "Replay buffer: SSD (2.4 GB file) · X written today, Y this session", and the log has a summary every hour. Pausing the replay stops the writes.
  - Saving a clip reads it back from the file on the save's own thread, through a second handle, so capture never waits. It streams the clip straight into the MP4 through a cache of a few 1 MB blocks (8 MB, up to 32 MB at very high bitrates), so a save adds only that much RAM however long the clip. Saving from Memory writes straight from the buffer, without a second copy.
- **Memory (`"memory"`).** Everything in RAM, as before 0.2.0: nothing is written to the SSD until you save. `replay.max_ram_mb` caps it (0 = automatic, never more than half the RAM).

The SSD can never stop the buffer. If a write or read fails, the disk fills up, or the SSD falls more than 32 MB behind, Reverie moves the buffer to RAM at the RAM limit, logs why, and shows a notice (in the overlay and as a tray notification). The stream carries on; only the history from before the switch is lost. Every minute it tries the SSD again; when the file works, it fills alongside the RAM buffer and takes over once it holds the full replay length, so switching back loses nothing. Saving settings or restarting Reverie also starts on the SSD again.

Play games in **borderless** or the default fullscreen (flip-model) mode. True exclusive fullscreen can't be captured without hooking the game, which Reverie will never do.

To remove Reverie: Settings > Apps > Installed apps, Reverie, Uninstall (or run `reverie.exe --uninstall` from Reverie's own folder: another copy says where the installed one is and sends you to Installed apps). While glean runs, it says to quit glean first. After you confirm, it asks a running Reverie to exit (waiting up to 30 s, so a recording is saved), then removes `reverie.exe`, the install folder `%LOCALAPPDATA%\Programs\Reverie` if nothing else is in it (a folder you chose, such as `C:\Tools\reverie`, stays), the Start menu entry, "Start with Windows" and its registry entries. Each of those goes only if it points at Reverie's own copy, and anything else in `HKEY_CURRENT_USER\Software\Reverie` stays. Windows can't delete a running exe, so the uninstaller moves its own `reverie.exe` to the temp folder (`reverie-removed-<number>.exe`), which Windows clears. A copy on another drive than the temp folder can't be moved there: the uninstaller says so, and you delete `reverie.exe` once its message is closed. Your clips and settings are kept: to remove those too, delete `%APPDATA%\reverie` and `%LOCALAPPDATA%\reverie`, and the clips folder if you want.

To reinstall after that, download `reverie.exe` and open it: it installs itself as for a new user, but with the settings you kept, and with "Start with Windows" on or off as it was when you removed Reverie. The uninstaller leaves a note for this in `HKEY_CURRENT_USER\Software\Reverie` (`Removed` and `RemovedStartWithWindows`), which the installed copy clears once it's set up. A cleanup tool may remove these. If it removes the settings, the download installs as for a new user. If it removes only the note and keeps the settings, the download is taken for an existing user's copy and runs from where you opened it, so keep it there or move it to a folder you keep first. A copy that was never removed stays where it is, as before.

### Coming from glean

Reverie doesn't update from glean: glean 0.4.7 accepts only builds signed as glean or rewind, from glean's or rewind's release address, so it refuses Reverie's address and signature. Quit glean (tray icon, Exit), then download `reverie.exe` and open it. It installs itself as for anyone new (see Installing, above), except that it leaves "Start with Windows" to the steps below. On its first start, Reverie:

- copies `%APPDATA%\glean\glean.toml` to `%APPDATA%\reverie\reverie.toml`, unchanged, unless that file already exists. Your clips folder comes with it, so clips keep going where they did (new installs use `Videos\Reverie`). A file with no `output.folder` in it, which only a hand-written one can be, saves to Reverie's default, `Videos\Reverie`, not glean's `Videos\glean`.
- if those settings load: copies glean's gallery thumbnails to `%LOCALAPPDATA%\reverie\thumbs`, never replacing one Reverie has, so the clips glean saved keep their pictures;
- then, once it is up, turns glean's "Start with Windows" entry into Reverie's, if it was on, so only Reverie starts at sign-in, and says "glean is now Reverie" with a card.

`%APPDATA%\reverie\glean-import` records how far that got, so a first start that's cut short (a crash, a power cut) is finished by the next one, as long as `reverie.toml` is still glean's file unchanged; otherwise Reverie keeps it and leaves "Start with Windows" with glean. If the copied settings don't load, Reverie treats them like any settings file with an error: it sets the file aside as `reverie.toml.bad`, starts on the defaults, says so, and leaves "Start with Windows" with glean. If the copy itself fails, Reverie says so and starts on the defaults; to try again, quit Reverie, delete `%APPDATA%\reverie` and start it. Turning on "Start with Windows" in Reverie while glean's entry is still there moves that entry over too.

Nothing of glean's is moved or deleted (its log isn't copied), so glean still works if you go back to it. Reverie and glean never run at the same time: Reverie says so and exits while glean is running, and glean exits while Reverie is. Once you're settled on Reverie, delete glean's folder, `%APPDATA%\glean` and `%LOCALAPPDATA%\glean`.

## Staying out of the game's way

- **Capture takes every frame the screen produces.** Each recorded frame is the newest one capture has delivered at that moment. On a monitor faster than the recording (240 Hz and 120 fps, say) the frames in between are thrown away. Asking Windows for only as many frames as are recorded was tried and removed: it saved about 2 points of GPU use in one synthetic test (a 240 fps scene on a 240 Hz monitor, RTX 5090), but frames then arrived roughly once per recorded frame, and some were missed in bursts when they lined up with Reverie's timer. The log says what capture asked for (`capture:` lines).
- **It copies as few frames as it can.** On the fast AV1 path the encoder reads captured frames where Windows put them. While a game steadily gives nearly two frames for each one recorded, Reverie also leaves Windows room for only the next frame, so the ones in between aren't copied just to be thrown away, and it records the first frame since the last read instead of the newest. It goes back to the newest when the game slows down or motion gets less even. If the picture stops during this, a short second capture fetches the screen as it is, so the recording ends on the right picture. If the encoder or the driver won't read captured frames, Reverie copies them, as it did before, and logs a warning.
- **Chores run in background mode.** Saving clips, update checks and downloads, and re-creating the SSD buffer run at Windows' background priority: low CPU, disk and memory priority. Writing a recording runs one step below normal. Capture, encoding and audio stay at normal priority, so frames are never dropped.

Measured in Destiny 2 with v0.1.0 (PresentMon, 1440p, 120 fps AV1, NVIDIA Instant Replay also running): average and 1% low frame rates with Reverie on and off were within run-to-run noise. Reverie used about 14 points of the video encoder, about 6 points of GPU, and 5-7% of one CPU core.

## Building

From macOS or Linux with [cargo-xwin](https://github.com/rust-cross/cargo-xwin):

    cargo xwin build --release --locked --target x86_64-pc-windows-msvc
    # -> target/x86_64-pc-windows-msvc/release/reverie.exe

On Windows: `cargo build --release`.

A build run from cargo's `target` folder (`target\debug` or `target\release`), or with `%APPDATA%` or `%LOCALAPPDATA%` pointed elsewhere (as the benchmark does), never installs itself, never starts the installed Reverie instead, and adds, changes or removes none of setup's entries (the Start menu entry, Installed apps, the record, or "Start with Windows"), and `--uninstall` from it removes nothing: it runs where it is, as 0.6.0 did. The import from glean still moves glean's "Start with Windows" over to it, as in 0.6.0. A copy of a build placed anywhere else behaves like a download.

Run the tests on any OS with `cargo test --locked`. Local runs skip MP4 round trips when `ffmpeg` or `ffprobe` is missing, and skip a codec's checks when ffmpeg lacks its encoder (`libsvtav1`, `libx265` or `libx264`).

On macOS and Linux that covers only the platform-independent core, which includes the overlay panel's layout, input and feedback form (`src/overlay/`): everything under `src/platform/` (capture, NVENC, audio, the tray, and the overlay's window and drawing) is compiled only for Windows. Off Windows, the panel's tests measure text in its embedded font with rustybuzz, a test-only dependency; on Windows they use DirectWrite, as the overlay does. To check that it still compiles from macOS or Linux, run `cargo xwin clippy --target x86_64-pc-windows-msvc --all-targets --locked`. Its tests run only on Windows, in CI or on the PC. [AGENTS.md](AGENTS.md) lists the checks to run before a pull request.

Every pull request and push to `main` builds `reverie.exe` and runs the tests on Windows. CI requires the media checks to run. To reproduce that locally, install FFmpeg with `libx265`, `libsvtav1`, `libx264`, and HEVC, AV1 and H.264 decoding, and put both `ffmpeg` and `ffprobe` on PATH.

    REVERIE_REQUIRE_MEDIA=1 cargo test --locked

In PowerShell, set `$env:REVERIE_REQUIRE_MEDIA = '1'` before running `cargo test --locked`. The tests use software codecs and need no NVIDIA GPU.

The NVENC bindings in `src/platform/nvenc_sys.rs` are generated from `third_party/nvenc/nvEncodeAPI.h`. To regenerate them, run `scripts/gen-nvenc-bindings.sh`.

## Releases and updates

To publish a release:

1. Bump `version` in `Cargo.toml` (and `Cargo.lock`, which `cargo build` updates) in a pull request, and merge it: `main` only takes changes through pull requests.
2. Once the checks on the merged `main` pass, pull `main` and run `scripts/release.sh /path/to/notes.md`, with the notes file outside the repository (an untracked file inside it counts as a dirty tree), or pass the notes as text: `scripts/release.sh "Fixes audio drift."`.

The script refuses if the tree is dirty, the tag `v<version>` already exists, the commit isn't `main`'s latest on GitHub, or the checks `main` requires ("Windows build and tests" and "Feedback relay tests") haven't finished and passed on that exact commit. Only the checks from the push to `main` or a manual run count, not the pull request's, and a check run again counts with its latest result. It refuses too if it can't reach GitHub, and there is no way to skip these checks. Just before publishing, it checks again that the commit is on `main` and its checks still pass. It runs the tests, builds `dist/reverie.exe`, signs it with the minisign key at `~/.config/rewind-release/rewind.key` (trusted comment `reverie <version>`; the key keeps the app's first name), checks the signature against the public key in `src/update.rs`, writes `dist/latest.json`, and creates the GitHub release with all three files.

The repository, `NoahHendrickson/reverie`, is named once in the app (`repo!` in `src/update.rs`), once in `scripts/release.sh`, once in the feedback relay (`DEFAULT_REPO` in `feedback-relay/lib/relay.js`) and in the download page's links (`site/index.html`).

How a running Reverie updates (`src/update.rs`, `src/platform/updater.rs`):

1. It fetches `https://github.com/NoahHendrickson/reverie/releases/latest/download/latest.json` over HTTPS (WinHTTP, User-Agent `reverie-updater/<version>`).
2. If that version is newer than its own, it offers the update. On your click it downloads `reverie.exe` from `https://github.com/NoahHendrickson/reverie/releases/download/` (at most 50 MB) and checks it: the SHA-256 must match, the minisign signature must verify against the key built into Reverie, and the signature's trusted comment must be exactly `reverie <version>`, so an old signed build can't pose as a new one. Only then is it written to `reverie.exe.new`.
3. It stops capture, renames the running `reverie.exe` to `reverie.exe.old`, moves `reverie.exe.new` into place, starts it with `--after-update`, and exits. The new version waits up to 30 s for the old one to exit, then deletes `reverie.exe.old`.
4. If any step fails, the renames are undone and the old version keeps running, with a notice. Every step is logged.

The overlay panel's font, Cinnabar Interface (a modified Geist), is embedded in the .exe from `third_party/fonts/` (the Regular, Medium and SemiBold static instances, about 300 KB). It is licensed under the SIL Open Font License 1.1; see `third_party/fonts/OFL.txt`. If it fails to load, the panel falls back to Segoe UI Variable Text, then Segoe UI.

The panel's icons are from the free [Hugeicons](https://hugeicons.com) set (Stroke Rounded), MIT-licensed (see `third_party/hugeicons/LICENSE.md`), drawn from their SVG path data in `src/icons.rs`. The pause icon was drawn for Reverie.

The chimes in `assets/chimes/` were made for Reverie and are embedded in the .exe (about 450 KB). `assets/chimes/make_chimes.py` makes them again, byte for byte.

The logo is Reverie's: a mark (`Icon::Logo` in `src/icons.rs`, 95 x 50) and the word "Reverie" as outlines (`Icon::Wordmark`, 297 x 52), both exported from the design as SVG paths. The tray icon uses the mark; the panel's header shows the mark beside a smaller wordmark, both in white. The mark's path also generates [assets/logo.svg](assets/logo.svg) for the project icon and `assets/reverie.ico` for Windows, the mark centred at full width in a square. The Windows build embeds all six sizes (16, 24, 32, 48, 64 and 256 pixels) in `reverie.exe`. Both files use the panel's blue accent, `#195EC5`, on a transparent background.

After changing the logo, regenerate both files on any OS and commit them with the change. `cargo test` checks that they're up to date.

    cargo test --test logo_assets -- --ignored

## First run on the PC: what to check

A hand check of a new build on the Windows PC. Do the steps in order, at the desktop first, then in a game's menus, then in real play.

1. **It starts.** The tray icon appears, and the log shows "replay buffer: 60 s on the SSD, ... MB file ... RAM overhead about 5 MB", the GPU, "starting encoder WxH @ 120 fps ... AV1", "NVENC AV1: ... B-frame(s)" (no "failed to start ... trying HEVC instead" warning) and "audio: system = ..." and "audio: mic = ..." naming the devices in use. A line "NVENC AV1: a ...-byte buffer ... regrouping" is fine; it records how the driver packs AV1 output.
2. **A desktop clip.** Move some windows around, then press Alt+F10. The "Clip saved" card should appear on the other monitor, and a file in the clips folder.
   - Check it with `ffprobe`: AV1 (`av01`) at native resolution and `avg_frame_rate=120/1`, `color_range=tv`, `color_primaries=bt709`, plus one AAC track named Mix (with the default Clip audio). A recording has Mix, Game, PC sounds and Mic, in that order, with only Mix enabled. `ffmpeg -v error -i clip.mp4 -f null -` should print nothing.
   - Check the colours look right. The encoder is told BT.709, so verify it.
   - Settings should show the codec as AV1 with the monitor's resolution beside it, and no "encoding H.264" or "encoding HEVC".
3. **Audio sync.** Clap on camera or mic while a video plays; the clap should line up across tracks and with the picture.
4. **Never stops.** Keep recording through each of these, then save a clip that spans them all; it should play straight through:
   - alt-tab
   - Netflix in Chrome, then in Edge
   - a Discord stream
   - your password manager
   - the lock screen
5. **Game and PC sounds tracks.** Record in a borderless game with Discord or a browser playing: the Game track should contain only the game, and PC sounds everything but the game. Switch to another game during the recording; both should follow it.
6. **Cost.** Compare frame rates with PresentMon: nothing recording, NVIDIA Instant Replay, then Reverie. `node bench/bench.cjs run` measures recording's cost on a scene it draws itself (see [bench/README.md](bench/README.md)). Once a minute the `nvenc: lock wait` log reports average and maximum waits per output, then the time to drain a whole batch, including sample conversion and input unmapping. A batch can contain several outputs when B-frames are enabled.
7. **Recording.** Press Alt+F9, play for a few minutes with an alt-tab in the middle, then press Alt+F9 again. The file should play from start to end with its audio, and the replay buffer should keep working throughout.
8. **Overlay and the mouse.** In a game's menus, open and close Alt+O a few times, then check that aiming and mouse speed feel exactly the same as before (compare a 360-degree turn distance on the mousepad). The overlay never touches mouse settings, so any difference is a bug to report.
