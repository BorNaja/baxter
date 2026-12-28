//! Starting other programs from a GUI.

use std::env::{self, consts::EXE_EXTENSION};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

/// Where Homebrew puts programs. An app opened from the Finder does not have it in its `PATH`.
const HOMEBREW: &[&str] = if cfg!(target_os = "macos") { &["/opt/homebrew/bin", "/usr/local/bin"] } else { &[] };

/// The program `name` on the `PATH`, or else from Homebrew
pub fn find(name: &str) -> Option<PathBuf> {
    find_in(name, env::var_os("PATH"), HOMEBREW)
}

fn find_in(name: &str, path: Option<OsString>, others: &[&str]) -> Option<PathBuf> {
    let folders = path.iter().flat_map(env::split_paths).chain(others.iter().map(PathBuf::from));
    folders.map(|folder| folder.join(name).with_extension(EXE_EXTENSION)).find(|file| file.is_file())
}

/// What to start `name` as: only where the `PATH` may lack it, by its full path
pub fn program(name: &str) -> OsString {
    let found = if HOMEBREW.is_empty() { None } else { find(name) };
    found.map_or_else(|| name.into(), Into::into)
}

/// Keep Windows from opening a console window for `command`, as it does for a console
/// program that is started by one without a console. Does nothing elsewhere.
pub fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::tests::temp_dir;

    #[test]
    fn programs_are_found_on_the_path_first() {
        let dir = temp_dir();
        let tool = |folder: &str| dir.join(folder).join("tool").with_extension(EXE_EXTENSION);
        for folder in ["path", "brew"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
            std::fs::write(tool(folder), "").unwrap();
        }
        let brew = dir.join("brew");
        let find = |path: Option<&str>| find_in("tool", path.map(|p| dir.join(p).into()), &[brew.to_str().unwrap()]);
        assert_eq!(find(Some("path")), Some(tool("path")));
        assert_eq!(find(Some("elsewhere")), Some(tool("brew")));
        assert_eq!(find(None), Some(tool("brew")));
        assert_eq!(find_in("other", None, &[brew.to_str().unwrap()]), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
