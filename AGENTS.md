# Reverie: notes for coding agents

Reverie is an always-on replay buffer and recorder for Windows and NVIDIA GPUs, in Rust: Windows.Graphics.Capture,
NVENC AV1 (or HEVC), WASAPI audio, MP4 out. It was called glean until 0.5.0 and rewind before 0.4.0.
[README.md](README.md) is the user guide and design notes; this file is what you need to work in the code.

## Rules that outrank any task

1. **Anti-cheat safety.** [ANTICHEAT.md](ANTICHEAT.md) lists what Reverie never does (no handles to other processes,
   no hooks or injection, no input simulation, no topmost or see-through windows, no elevation). If a feature needs one
   of those, it isn't built: a see-through overlay is refused, whether by `WS_EX_LAYERED`, DWM blur or a transparent
   swap chain. `tests/anticheat_guard.rs` fails on forbidden names in code under `src/` or `build.rs`, strings and
   tests included; in `src/`, only text after `//` is skipped. It can't catch everything, so check new code and
   crates against the list by hand.
2. **Updates from 0.5.0 on keep working with no manual steps.** People update in the app, so a release must install
   over any version from 0.5.0. Don't change what an installed copy relies on: the feed URL, `latest.json` fields,
   download prefix, signed name and public key (in `src/update.rs`), the exe swap and `--after-update` (in
   `src/platform/updater.rs`), or the asset name `reverie.exe` (`scripts/release.sh`), which the download page links to.
3. **Old settings files keep loading.** `Config` uses `deny_unknown_fields`, and a file that doesn't load is set aside
   as `reverie.toml.bad` and every setting resets. Never rename or remove a settings field; keep reading old ones and
   carry them over (see the 0.2.x audio switches and `bitrate_mbps` in `src/config.rs`), with a test that an old file
   still loads. Give every new field a default. An older version refuses a file with a field it doesn't know, so a
   field whose default means "unset" is written only when set (`skip_serializing_if`, as `max_mbps` and `quality`
   are); a plain on/off or number, like `notice.volume`, is always written. List a new field in the settings file's
   header comment (`HEADER` in `src/platform/paths.rs`) and in the README.
4. **Picture quality ranks above file size.** Variable bitrate is welcome; caps or presets that save space at the
   picture's expense are not.
5. **Don't undo earlier fixes.** A performance change must keep every earlier fix; the tests and the commit messages
   record them. Say in the PR how you checked.
6. **Measured claims only.** The benchmark is one synthetic scene on one PC. Don't write that Reverie uses less GPU
   than NVIDIA, makes smaller files overall or smoother clips.
7. **Old names that stay on purpose.** Don't "fix" these: glean's lock name and the import from glean's folders
   (`src/rename.rs`, `src/platform/rename.rs`, `tray::single_instance`), the glean and rewind test fixtures in
   `tests/fixtures/update/`, the signing key's `rewind` path in `scripts/release.sh`, and old version numbers in docs
   and the bench baseline (which measured glean 0.4.3).

## Where things are

| Path | What |
|---|---|
| `src/*.rs`, `src/mux/`, `src/holds/`, `src/feedback/` | Platform-free core, tested on any OS: settings (`config.rs`), replay buffer in RAM (`ring.rs`) or on the SSD (`disk_ring.rs`, `replay.rs`), MP4 writers (`mux/`), rate control and Auto bitrate, update checks (`update.rs`), the move from glean (`rename.rs`) |
| `src/platform/` | Windows only (`#[cfg(windows)]`): app state (`app.rs`), tray and hotkeys (`tray.rs`), capture, NVENC (`nvenc.rs`, `nvenc/`), the video and audio threads, clip saving and recording, the updater, the Alt+O overlay (`overlay/`) |
| `src/platform/nvenc_sys.rs` | Generated NVENC bindings (11,000 lines). Don't edit; regenerate with `scripts/gen-nvenc-bindings.sh` |
| `tests/` | MP4 round trips against ffmpeg, the anti-cheat guard, the logo files, the bench pipeline |
| `bench/` | The benchmark: Node and a C# scene program. [bench/README.md](bench/README.md) |
| `feedback-relay/` | Vercel function that turns in-app bug reports into GitHub issues. [feedback-relay/README.md](feedback-relay/README.md) |
| `site/` | The download page. Merging a change under `site/` to `main` publishes it at once (`.github/workflows/pages.yml`) |
| `scripts/` | `release.sh` (build, sign, publish) and `gen-nvenc-bindings.sh` |
| `assets/`, `third_party/` | Icon, logo, chimes; the embedded font, icon paths and the NVENC header, with their licences |

## Commands

From the repo root. Times are from an Apple Silicon Mac.

| Check | Command | Where it runs |
|---|---|---|
| All tests, as CI runs them | `REVERIE_REQUIRE_MEDIA=1 cargo test --locked` | Any OS, 10 to 15 s. Needs `ffmpeg` and `ffprobe` with libx265, libsvtav1 and an AV1 decoder. Without the variable, missing tools make the MP4 round trips pass without checking anything |
| Lint the core | `cargo clippy --all-targets --locked` | Any OS. Clean on `main` |
| Compile and lint `src/platform/` | `cargo xwin clippy --target x86_64-pc-windows-msvc --all-targets --locked` | macOS or Linux with [cargo-xwin](https://github.com/rust-cross/cargo-xwin): about 35 s the first time, seconds after. 0.5.2 has 7 warnings (collapsible `if`, `sort_by_key`, `chunks_exact`) in `app.rs`, `audio.rs`, `nvenc.rs` and `nvenc/tests.rs`; add none |
| Compile the Windows tests | `cargo xwin test --no-run --target x86_64-pc-windows-msvc --locked` | macOS or Linux, about 30 s the first time. They run only on Windows: in CI, or on the PC |
| Build `reverie.exe` | `cargo xwin build --release --locked --target x86_64-pc-windows-msvc` | macOS or Linux, about 30 s. On Windows: `cargo build --release` |
| Bench self-test | `node bench/bench.cjs selftest --pipeline` | Any OS with Node 20+, cargo, and `ffmpeg` and `ffprobe` built with libvmaf and libsvtav1, about 90 s. No GPU |
| Feedback relay tests | `cd feedback-relay && npm test` | Node 24, under a second. No install, no network |
| Logo files | `cargo test --test logo_assets -- --ignored` | Any OS. Rewrites `assets/logo.svg` and `assets/reverie.ico`; commit them with a logo change |
| NVENC bindings | `scripts/gen-nvenc-bindings.sh` | macOS with bindgen and a cargo-xwin cache. Output matches `main` |

On macOS and Linux, `cargo test` never compiles `src/platform/` (about 140 of its tests). After changing it, run the
`cargo xwin` checks and rely on CI for its tests. Not run for this file, and not in CI:

- The overlay screenshots: in PowerShell, `$env:REVERIE_UI_SHOTS = '<folder>'; cargo test --lib overlay_screenshots
  -- --ignored`. They need Windows (software Direct2D) but no GPU or display; the PNGs show a layout change.
- The hardware tests, `cargo test --lib -- --ignored hardware_`, and live benchmark runs, `node bench/bench.cjs run`.
  They need the owner's Windows PC with its NVIDIA GPU: ask the owner, who runs them or says when the PC is free.
  Benchmarks keep GPU load low on purpose (see bench/README.md).

Don't run plain `cargo test -- --ignored`: on Windows it starts the hardware tests, the bench and screenshot tests
fail without their environment variables, and it can rewrite the logo files.

**Formatting:** there is no rustfmt config, and the code is not rustfmt-formatted. Don't run `cargo fmt` (it rewrites
almost every file). Match the style around you; most lines stay under 120 characters.

## CI, pull requests and releases

- `main` takes changes only through pull requests, and two checks must pass (`.github/workflows/checks.yml`):
  **Windows build and tests** (`cargo build`, `cargo test` with `REVERIE_REQUIRE_MEDIA=1`, the bench self-test; about
  6 to 8 minutes) and **Feedback relay tests**. Version tags can't be moved or deleted.
- Merging, releasing, tagging and deleting need the owner's approval. So does deploying the feedback relay (manual,
  see its README).
- A release is a pull request that bumps `version` in `Cargo.toml` and `Cargo.lock`. After it merges and the checks
  on `main` pass, the owner runs `scripts/release.sh` on `main` (README, "Releases and updates"). The notes appear
  on the public GitHub release, so write them for users.
- No emojis in code, comments, docs, commits or PRs. End each commit message with a `Co-Authored-By:` line and each
  PR description with a line naming the model that did the work.

## Writing docs

Plain, short sentences that say what happens, as in the existing docs. Say what was measured and on what, and mark
what hasn't been checked on the PC. When behaviour changes, update the README section that describes it.
