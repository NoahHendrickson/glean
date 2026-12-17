# Reverie: notes for coding agents

Reverie is an always-on replay buffer and recorder for Windows and NVIDIA GPUs, in Rust: Windows.Graphics.Capture,
NVENC AV1 (or HEVC), WASAPI audio, MP4 out. More in [README.md](README.md) (user guide, building, releases),
[ANTICHEAT.md](ANTICHEAT.md), [bench/README.md](bench/README.md) (the benchmark) and
[feedback-relay/README.md](feedback-relay/README.md) (in-app bug reports to GitHub issues).

## Rules that outrank any task

1. **Anti-cheat safety.** ANTICHEAT.md lists what Reverie never does: no handles to other processes, no hooks or
   injection, no input simulation, no elevation, no topmost or see-through windows (`WS_EX_LAYERED`, DWM blur and
   transparent swap chains included). A feature that needs one isn't built. `tests/anticheat_guard.rs` fails on
   forbidden names anywhere in `src/` or `build.rs`, strings and tests included (only `//` comments in `src/` are
   skipped). It can't see inside crates, so check new code and crates against the list by hand.
2. **Updates from 0.5.0 on keep working with no manual steps.** A release must install over any version from 0.5.0.
   Don't change what an installed copy relies on: the feed URL, `latest.json` fields, download prefix, signed name,
   public key and `--after-update` (`src/update.rs`), the exe swap (`src/platform/updater.rs`), or the asset name
   `reverie.exe` (`scripts/release.sh`), which the download page links to.
3. **Old settings files keep loading.** `Config` uses `deny_unknown_fields`; a file that doesn't load is set aside as
   `reverie.toml.bad` and every setting resets. Never rename or remove a field: keep reading old ones and carry them
   over (as `bitrate_mbps` in `src/config.rs`), with a test that an old file still loads. Give every new field a
   default. Older versions refuse fields they don't know, so a field whose default means "unset" is written only
   when set (`skip_serializing_if`, as `max_mbps`); a plain on/off or number, like `notice.volume`, is always
   written. List new fields in `HEADER` (`src/platform/paths.rs`) and the README.
4. **Picture quality ranks above file size.** Variable bitrate is welcome; caps or presets that save space at the
   picture's expense are not.
5. **Don't undo earlier fixes.** A performance change must keep every earlier fix; the tests and commit messages
   record them. Say in the PR how you checked.
6. **Measured claims only.** Say what was measured and on what, and mark what hasn't been checked on the PC. The
   benchmark is one synthetic scene on one PC: don't write that Reverie uses less GPU than NVIDIA, makes smaller
   files overall or smoother clips.
7. **Old names stay on purpose.** Reverie was glean until 0.5.0 and rewind before 0.4.0. Don't "fix" glean's lock
   name and the import from glean's folders (`src/rename.rs`, `src/platform/rename.rs`, `tray::single_instance`),
   the fixtures in `tests/fixtures/update/`, the signing key's `rewind` path in `scripts/release.sh`, or old version
   numbers in docs and the bench baseline.

## Layout

- `src/` outside `platform/` is the platform-free core, tested on any OS. `src/platform/` is Windows only
  (`#[cfg(windows)]`): capture, NVENC, audio, tray, updater, and the overlay's window and drawing. The overlay
  panel's model, layout and input are shared, in `src/overlay/`.
- `src/platform/nvenc_sys.rs` is generated: don't edit it; run `scripts/gen-nvenc-bindings.sh`.
- `site/` is the download page: merging a change under it to `main` publishes it at once.

## Checks

- `REVERIE_REQUIRE_MEDIA=1 cargo test --locked`, as CI runs it, and `cargo clippy --all-targets --locked` (clean on
  `main`). Without the variable, missing ffmpeg tools make the MP4 round trips pass without checking anything;
  README, "Building", lists what ffmpeg needs.
- On macOS and Linux, `cargo test` never compiles `src/platform/`. After changing it, run
  `cargo +1.100.1 xwin clippy --target x86_64-pc-windows-msvc --all-targets --locked -- -D warnings` and rely on CI
  for its tests.
- CI also runs `node bench/bench.cjs selftest --pipeline` (no GPU), in `feedback-relay/`, `npm test`, and clippy on
  Windows with warnings as errors, in the "Windows build and tests" check. Clippy there is pinned to Rust 1.100.1 in
  `checks.yml`; moving it is its own pull request that fixes what the new clippy finds, with this line updated.
- Hardware tests (`hardware_`) and live benchmark runs need the owner's Windows PC and its GPU: ask the owner.
  Benchmarks keep GPU load low on purpose. Overlay screenshots need Windows but no GPU
  (`src/platform/overlay/shots.rs`). Never run plain `cargo test -- --ignored`: on Windows it starts the hardware
  tests, and it can rewrite the logo files.
- Don't run `cargo fmt`: the code isn't rustfmt-formatted and it rewrites almost every file. Match the style around
  you; most lines stay under 120 characters.

## Pull requests and releases

- `main` takes changes only through pull requests with two passing checks (`.github/workflows/checks.yml`).
- Merging, releasing, tagging, deleting and deploying the feedback relay need the owner's approval.
- A release is a pull request that bumps `version` in `Cargo.toml` and `Cargo.lock`; the owner then runs
  `scripts/release.sh` on the merged main (README, "Releases and updates"). It refuses until main's required checks
  pass on that commit. Its notes are public, so write them for users.
- No emojis anywhere. End each commit message with a `Co-Authored-By:` line and each PR description with a line
  naming the model that did the work.
- Write docs in plain, short sentences that say what happens. When behaviour changes, update the README section
  that describes it.
