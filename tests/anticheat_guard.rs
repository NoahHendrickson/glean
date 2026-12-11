//! Enforces ANTICHEAT.md mechanically: the build fails if any source file
//! uses an API that touches another process, hooks input, simulates input,
//! elevates privileges, or draws a topmost window over the game.

use std::path::Path;

const FORBIDDEN: &[(&str, &str)] = &[
    ("OpenProcess", "opens a handle to another process"),
    ("NtOpenProcess", "opens a handle to another process"),
    ("DuplicateHandle", "can duplicate a handle into or out of another process"),
    ("QueryFullProcessImageName", "needs a handle to the target process"),
    ("GetModuleFileNameEx", "needs a handle to the target process"),
    ("EnumProcessModules", "needs a handle to the target process"),
    ("ReadProcessMemory", "reads another process's memory"),
    ("WriteProcessMemory", "writes another process's memory"),
    ("VirtualAllocEx", "allocates memory in another process"),
    ("CreateRemoteThread", "injects code into another process"),
    ("SetWindowsHookEx", "installs a hook (injection or input hook)"),
    ("SendInput", "simulates input"),
    ("keybd_event", "simulates input"),
    ("mouse_event", "simulates input"),
    ("SeDebugPrivilege", "elevated debug privilege"),
    ("AdjustTokenPrivileges", "privilege escalation"),
    ("SetFileValidData", "needs the SE_MANAGE_VOLUME_NAME privilege"),
    ("SeManageVolumePrivilege", "privilege escalation"),
    ("SE_MANAGE_VOLUME_NAME", "privilege escalation"),
    ("WS_EX_TOPMOST", "topmost window over the game"),
    ("HWND_TOPMOST", "topmost window over the game"),
    ("WS_EX_TRANSPARENT", "click-through window over the game"),
    ("ClipCursor", "changes the cursor the game relies on"),
    ("SetCursorPos", "moves the cursor"),
    ("SystemParametersInfo", "can change mouse speed or other global settings"),
    ("requireAdministrator", "elevation manifest"),
    ("SetWindowDisplayAffinity", "hides windows from capture, as cheat overlays do"),
    ("WS_EX_LAYERED", "layered window, the basis of see-through overlays"),
    ("SetLayeredWindowAttributes", "see-through window over the game"),
    ("SetWinEventHook", "installs an event hook"),
    ("TH32CS_SNAPMODULE", "lists another process's modules"),
    ("Module32First", "lists another process's modules"),
    ("NtQueryInformationProcess", "queries another process"),
    ("GetProcessImageFileName", "needs a handle to the target process"),
    ("OpenThread", "opens a handle to another process's thread"),
    ("DebugActiveProcess", "attaches a debugger to another process"),
    ("BlockInput", "blocks the user's input"),
    ("GetAsyncKeyState", "polls the keyboard globally, like a keylogger"),
    ("RegisterRawInputDevices", "can read input meant for other windows"),
    ("RIDEV_INPUTSINK", "reads input meant for other windows"),
    ("\"runas\"", "asks for elevation"),
];

fn scan(dir: &Path, hits: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            scan(&path, hits);
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !matches!(ext, "rs" | "manifest" | "rc" | "xml" | "toml") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for (n, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            for (name, why) in FORBIDDEN {
                if code.contains(name) {
                    hits.push(format!("{}:{}: `{name}` ({why})", path.display(), n + 1));
                }
            }
        }
    }
}

#[test]
fn no_forbidden_apis() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut hits = Vec::new();
    scan(&root.join("src"), &mut hits);
    if root.join("build.rs").exists() {
        let text = std::fs::read_to_string(root.join("build.rs")).unwrap();
        for (name, why) in FORBIDDEN {
            if text.contains(name) {
                hits.push(format!("build.rs: `{name}` ({why})"));
            }
        }
    }
    assert!(hits.is_empty(), "ANTICHEAT.md violations:\n{}", hits.join("\n"));
}
