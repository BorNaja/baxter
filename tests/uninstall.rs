//! Runs `uninstall.sh` in a home directory of its own.
#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// What baxter stores, and what is not its own to remove
const STORED: [&str; 13] = [
    "cache/baxter/covers/1.img",
    "cache/baxter/covers/1-2.tmp",
    "cache/baxter/comicvine/1.json",
    "cache/baxter/staging/baxter-1-0/a b.part",
    "data/baxter/history.json",
    "data/baxter/history.json.tmp",
    "data/baxter/history.corrupt-1.json",
    "data/baxter/history.lock",
    "data/baxter/instance.lock",
    "config/baxter/config.toml",
    "config/baxter/config.toml.tmp",
    "config/baxter/config.backup-1.toml",
    "config/baxter/config.corrupt-1-2.toml",
];
const OTHER: [&str; 8] = [
    "cache/baxter/staging/kept-1-1/Saga/Saga.cbz",
    "cache/baxter/staging/baxter-1-2/Old.cbz",
    "cache/baxter/staging/baxter-comics/a.cbz",
    "data/baxter/Comics/a.cbz",
    "config/baxter/notes.txt",
    "config/baxter/config.backup-mine.toml",
    "config/baxter/config.backup-.toml",
    "home/Downloads/Comics/a.cbz",
];
const PROGRAM: [&str; 2] = ["home/.local/bin/baxter", "data/applications/baxter.desktop"];

/// A home directory with a space in its name
fn home(name: &str, files: &[&str]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("baxter uninstall-{}-{name}", std::process::id()));
    fs::create_dir_all(root.join("home")).unwrap();
    for file in files.iter().chain(&PROGRAM) {
        fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        fs::write(root.join(file), "x").unwrap();
    }
    root
}

fn uninstall(root: &Path, args: &[&str]) -> (Output, String) {
    let output = Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("uninstall.sh"))
        .args(args)
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    (output, said)
}

fn there(root: &Path, files: &[&str]) -> usize {
    files.iter().filter(|f| root.join(f).exists()).count()
}

#[test]
fn data_stays_unless_asked() {
    let root = home("default", &STORED);
    let (_, said) = uninstall(&root, &["--dry-run", "--purge"]);
    assert_eq!((there(&root, &STORED), there(&root, &PROGRAM)), (STORED.len(), PROGRAM.len()), "{said}");
    assert!(said.contains("config.backup-1.toml") && said.contains("covers (2 files)"), "{said}");

    let (output, said) = uninstall(&root, &["--purge", "--all"]);
    assert_eq!((output.status.code(), there(&root, &PROGRAM)), (Some(2), PROGRAM.len()), "{said}");
    assert!(uninstall(&root, &["--help"]).1.contains("--purge"));

    let (output, said) = uninstall(&root, &[]);
    assert!(output.status.success() && said.starts_with("Removed baxter. Kept your comics, "), "{said}");
    assert_eq!((there(&root, &STORED), there(&root, &PROGRAM)), (STORED.len(), 0));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_purge_removes_only_what_baxter_stored() {
    let all: Vec<&str> = STORED.into_iter().chain(OTHER).collect();
    let root = home("purge", &all);
    fs::write(root.join("data/baxter/history.json"), "\"error\": \"Kept /c/staging/baxter-1-2/Saga: full\"").unwrap();
    // A directory of the user's behind a name of ours
    std::os::unix::fs::symlink(root.join("home/Downloads"), root.join("cache/baxter/staging/baxter-3-3")).unwrap();
    let (output, said) = uninstall(&root, &["--purge"]);
    assert!(output.status.success(), "{said}");
    assert_eq!((there(&root, &STORED), there(&root, &OTHER)), (0, OTHER.len()), "{said}");
    fs::remove_dir_all(root).unwrap();

    // Nothing is left of its directories without files of others
    let root = home("clean", &STORED);
    uninstall(&root, &["--remove-data"]);
    assert_eq!(there(&root, &["cache/baxter", "data/baxter", "config/baxter"]), 0);
    let (output, said) = uninstall(&root, &["--purge"]);
    assert!(output.status.success() && said.contains("None"), "{said}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_relative_directory_is_not_taken() {
    let root = home("relative", &["home/.config/baxter/config.toml", "home/x/baxter/config.toml"]);
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("uninstall.sh");
    let run = |home: &str| {
        let mut command = Command::new("sh");
        command.arg(&script).arg("--purge").current_dir(root.join("home")).env("HOME", home).env("XDG_CONFIG_HOME", "x");
        command.env("XDG_DATA_HOME", "").env("XDG_CACHE_HOME", "").stdin(Stdio::null()).output().unwrap()
    };
    assert!(!run("").status.success());
    assert!(run(root.join("home").to_str().unwrap()).status.success());
    assert_eq!(there(&root, &["home/.config/baxter/config.toml", "home/x/baxter/config.toml"]), 1);
    assert!(root.join("home/x/baxter/config.toml").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn nothing_is_purged_while_baxter_runs() {
    if !Command::new("flock").arg("--version").stdout(Stdio::null()).status().is_ok_and(|s| s.success()) {
        return;
    }
    // The second is all that baxter 0.1.0 locks
    for name in ["instance", "history"] {
        let root = home(name, &STORED);
        let lock = File::open(root.join(format!("data/baxter/{name}.lock"))).unwrap();
        lock.try_lock().unwrap();
        let (output, said) = uninstall(&root, &["--purge"]);
        assert_eq!(output.status.code(), Some(1), "{said}");
        assert_eq!((there(&root, &STORED), there(&root, &PROGRAM)), (STORED.len(), PROGRAM.len()), "{said}");
        fs::remove_dir_all(root).unwrap();
    }
}
