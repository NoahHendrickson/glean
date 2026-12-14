// No console window when launched from the tray / at login.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    reverie::platform::run()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Reverie only runs on Windows. On other systems, `cargo test` exercises the core.");
    std::process::exit(1);
}
