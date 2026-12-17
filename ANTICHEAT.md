# Anti-cheat safety rules

Reverie is used next to games protected by kernel anti-cheat (BattlEye, and possibly EAC, Vanguard or FACEIT). A false flag can get the user's account banned, so **these rules outrank every feature**. If a feature can only be built by breaking one, the feature isn't built.

Nobody outside an anti-cheat vendor can guarantee how its closed detection behaves. The strategy is therefore to do only what widely used, legitimate software already does in those games every day: Discord screen share, OBS Display Capture, the Windows Snipping Tool, the Xbox Game Bar and NVIDIA's own overlay.

## Never

1. **Never open a handle to a game process.** No `OpenProcess`, `DuplicateHandle` or `NtOpenProcess` against any process except Reverie's own, not even with `PROCESS_QUERY_LIMITED_INFORMATION`.
   - Get process IDs from `GetWindowThreadProcessId`.
   - Get executable names from a `CreateToolhelp32Snapshot` process list. Neither opens the target.
2. **Never inject, hook or patch.** No DLL injection, no `SetWindowsHookEx` of any kind (including low-level keyboard and mouse hooks), no detours, no IAT or vtable hooks, no `Present` hooks, and no graphics-hook DLLs. That rules out OBS-style Game Capture.
3. **Never read or write another process's memory.** No `ReadProcessMemory` or `WriteProcessMemory`, and no shared-memory tricks with the game.
4. **Never simulate input.** No `SendInput`, `keybd_event` or `mouse_event`.
5. **Never draw into or permanently over the game.** No in-game overlay (that needs injection), and no always-on-top (`WS_EX_TOPMOST`), click-through (`WS_EX_TRANSPARENT`), see-through (`WS_EX_LAYERED`, DWM blur or a transparent swap chain) or invisible windows lying over the game. Those are how cheat overlays (ESP) work, and anti-cheats scan for them.
   - The Reverie overlay (Alt+O) is an ordinary window. It is only created when the user presses the hotkey, takes focus the way alt-tabbing to Discord does, accepts mouse and keyboard input, and is destroyed when closed.
   - It uses the real Windows cursor and never touches the game's input. On close it hands focus back to the window that had it.
   - Over a borderless game it looks like an overlay because the game stays visible behind it.
6. **Never elevate.** Reverie runs as a normal user. No admin manifest, no `SeDebugPrivilege`, no `SeManageVolumePrivilege` (so no `SetFileValidData`), no services, no drivers and no kernel code.
7. **Never disguise the binary.** No packers (such as UPX), no obfuscation, no randomized names and no hiding from the process list. The .exe is a plain release build named `reverie.exe` (`glean.exe` before 0.5.0, and `rewind.exe` before 0.4.0).
8. **Never touch the game's files or settings** (configs, caches, install folder).

## Allowed, because common legitimate software does the same

| What Reverie does | How | Who else does it |
|---|---|---|
| Capture the monitor | `Windows.Graphics.Capture` (`CreateForMonitor`) only. There is no other capture path | Discord, OBS Display Capture, Snipping Tool, Teams |
| Encode video | NVENC through `nvEncodeAPI64.dll` from the installed driver, on Reverie's own D3D11 device | OBS, Discord, Sunshine, NVIDIA App |
| Capture game-only audio, and everything except the game | WASAPI process loopback (`AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`) by PID, in include or exclude mode. The PID comes from the foreground-window check (or is Reverie's own, when no game is detected); no handle is opened. The capture runs inside the Windows audio service, not in the game | OBS Application Audio Capture, Discord app audio |
| Capture the system mix and the mic | WASAPI loopback and capture | Every recorder and voice chat app |
| Save hotkey | `RegisterHotKey` | Discord, Spotify, ShareX, Game Bar |
| Detect that a game is running | `GetForegroundWindow` and `GetWindowRect` compared to the monitor, plus a Toolhelp32 snapshot for the .exe name (taken only when a new fullscreen process comes to the foreground). While you are alt-tabbed, `IsWindow` on the game's window says whether it still runs, with the snapshot only once that window is gone. None of these opens the game | Discord game activity, Game Bar |
| Start at login | A per-user `HKCU\...\Run` entry | Most tray apps |
| Overlay panel (Alt+O) | A normal, opaque focused popup window, created on demand and destroyed on close | Discord, Spotify, Steam's own windows, any app you alt-tab to |
| "Clip saved" notice | A small, normal, opaque window (`WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`, not topmost) shown only on a monitor that is neither recorded nor covered by a fullscreen window, so never over the game. It never takes focus and is destroyed after a few seconds. When a clip save starts, and once a recording is written, Reverie plays a short chime of its own (a WAV built into it, through `PlaySound`, an ordinary sound like any app's); nothing touches the game's audio. With no such monitor, a tray notification only while nothing is fullscreen. No `SetWindowDisplayAffinity` (cheats use it to hide overlays from anti-cheat screenshots) | Discord and Steam's own notification popups, any app's window on a second monitor |
| Keep the replay buffer on the SSD | One ordinary file in Reverie's own `%LOCALAPPDATA%\reverie` folder, opened only by Reverie as the current user: unbuffered I/O, preallocated with `SetFileInformationByHandle(FileAllocationInfo)`, deleted on close. No `SetFileValidData`, no `SE_MANAGE_VOLUME_NAME` or any other privilege, no driver, no service | NVIDIA Instant Replay (its temp file), OBS recording, every browser and game launcher cache |
| Restart after a crash | `RegisterApplicationRestart`, a per-user registration with Windows Error Reporting, which starts Reverie's own exe again after a crash or hang. After a crash on its UI thread, Reverie starts its own exe itself, as the updater does. Never within a minute of starting. No service, no scheduled task, no watchdog process | Office, Visual Studio, browsers and most apps with crash recovery |
| Check for and install updates | An HTTPS request to GitHub through WinHTTP. On your click it replaces its own `reverie.exe`, in its own folder, as the current user, then restarts itself. No elevation, no service, no scheduled task, and never during a recording | Discord, Spotify, OBS and most tray apps' self-updaters |
| Install itself on first run, and be found in Start | A new user's downloaded `reverie.exe` writes a copy of itself to `%LOCALAPPDATA%\Programs\Reverie`, starts it with `CreateProcess` and exits. The copy adds a `Reverie.lnk` shortcut to the user's own Start menu folder (the shell's `ShellLink` object), an Installed apps entry under `HKCU\...\Uninstall\Reverie`, a record under `HKCU\Software\Reverie` and the per-user Run entry. All per-user, no elevation, no service, no scheduled task, no installer framework. The copy is the same plain `reverie.exe`, byte for byte, not packed or renamed | Discord, Slack, VS Code (user install), Spotify, and every per-user installer |
| Open the overlay when started again | A second start finds the running Reverie's own tray window with `FindWindowW` (by its class name) and sends it a registered message with `SendMessageTimeoutW`; `GetWindowThreadProcessId` names that process for `AllowSetForegroundWindow`, so the overlay may take focus. No handle to any process is opened, and only Reverie's own window is messaged | Any single-instance app that brings its window forward when opened twice |
| Remove itself from Installed apps | `reverie.exe --uninstall`, run by Windows as the current user: asks a running Reverie to exit with the same message, deletes its own shortcut, entries and files, moves its own running exe to the temp folder (a rename, as the updater does), and leaves two values in its own `HKCU\Software\Reverie` key saying it was removed, so a later download reinstalls with the settings kept. Nothing else is touched | Per-user uninstallers (Inno Setup, NSIS, Squirrel) |
| Move over from glean (its old name) | On its first start, copies glean's settings file and gallery thumbnails into its own folders, reading glean's files without changing them, and moves glean's per-user `HKCU\...\Run` entry to its own name. All as the current user, with no elevation | Any app that brings its settings across from an earlier version |

## Review checklist for every change

`tests/anticheat_guard.rs` runs with `cargo test` and fails the build on these names and more, anywhere in code under `src/` or in `build.rs`; it can't see what a dependency does inside, so the rest of the list is by hand.

- [ ] No new Win32 call from the "Never" list. Grep for `OpenProcess`, `SetWindowsHookEx`, `ReadProcessMemory`, `WriteProcessMemory`, `SendInput`, `CreateRemoteThread`, `VirtualAllocEx`, `SeDebugPrivilege`, `SetFileValidData`, `SeManageVolumePrivilege`, `WS_EX_TOPMOST`, `WS_EX_TRANSPARENT`, `WS_EX_LAYERED`, `SetLayeredWindowAttributes`, `SetWindowDisplayAffinity`, `ClipCursor` and `SetCursorPos`.
- [ ] No new dependency that does any of those things internally. Check the crates added to `Cargo.toml`.
- [ ] Still runs as a normal user with no manifest elevation.
