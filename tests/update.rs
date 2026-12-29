//! Runs `update.sh` in a folder of its own, with a repository of its own in place of GitHub.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const LIB: &str = "mod a;\npub use a::f;\n";
const MODULE: &str = "pub fn f() {}\n";
/// Compiles the sources, as the real one does
const INSTALL: &str = "#!/bin/sh\nset -eu\ncd \"$(dirname \"$0\")\"\n\
    rustc --crate-name t --crate-type lib --emit metadata -o \"$HOME/built\" src/lib.rs\necho Installed\n";

fn write(dir: &Path, files: &[(&str, &str)]) {
    use std::os::unix::fs::PermissionsExt;
    for (name, text) in files {
        let file = dir.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, text).unwrap();
        if name.ends_with(".sh") {
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let own = ["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false"];
    let done = Command::new("git").current_dir(dir).args(own).args(args).output().unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
}

/// An installed folder that has `src/a.rs`, and a newer repository that has `src/a/mod.rs`
fn folders(name: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("baxter update-{}-{name}", std::process::id()));
    let (dir, github) = (root.join("my baxter"), root.join("github"));
    let update = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("update.sh")).unwrap();
    let both = [("update.sh", update.as_str()), ("install.sh", INSTALL), ("src/lib.rs", LIB)];
    write(&dir, &both);
    write(&dir, &[("src/a.rs", MODULE), ("src/old/x y.rs", ""), ("notes.txt", "mine")]);
    write(&github, &both);
    write(&github, &[("src/a/mod.rs", MODULE)]);
    git(&github, &["init", "--quiet"]);
    git(&github, &["add", "."]);
    git(&github, &["commit", "--quiet", "-m", "new"]);
    (root, dir)
}

/// Whether it went well, and what was said
fn update(root: &Path, dir: &Path, answer: &str) -> (bool, String) {
    fs::create_dir_all(root.join("home")).unwrap();
    let mut child = Command::new("sh")
        .arg(dir.join("update.sh"))
        // git takes the repository here for the one on GitHub
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", format!("url.file://{}.insteadOf", root.join("github").display()))
        .env("GIT_CONFIG_VALUE_0", "https://github.com/BorNaja/baxter")
        .env("RUSTUP_HOME", rustup_home())
        .env("HOME", root.join("home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // It may have ended without a question
    let _ = child.stdin.take().unwrap().write_all(answer.as_bytes());
    let output = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    (output.status.success(), said)
}

/// `rustc` may be that of rustup, which looks in the home directory for its toolchains
fn rustup_home() -> PathBuf {
    std::env::var_os("RUSTUP_HOME")
        .map_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".rustup"), PathBuf::from)
}

fn backups(root: &Path) -> Vec<PathBuf> {
    let files = fs::read_dir(root).unwrap().map(|e| e.unwrap().path());
    files.filter(|f| f.extension().is_some_and(|e| e == "gz")).collect()
}

#[test]
fn a_module_that_moved_does_not_break_the_build() {
    let (root, dir) = folders("yes");
    let (ok, said) = update(&root, &dir, "y\n");
    assert!(ok && said.contains("Installed") && !said.contains("E0761"), "{said}");
    let (_, removed) = said.split_once("no longer has these").unwrap();
    assert!(removed.contains("  src/a.rs\n") && removed.contains("  src/old/x y.rs\n"), "{said}");
    assert!(!removed.contains("lib.rs") && !said.contains("notes.txt"), "{said}");
    assert!(!dir.join("src/a.rs").exists() && !dir.join("src/old").exists() && dir.join("src/a/mod.rs").is_file());
    // What is not among the sources stays, and all of it is in the backup
    assert_eq!(fs::read_to_string(dir.join("notes.txt")).unwrap(), "mine");
    let [backup] = &backups(&root)[..] else { panic!("{said}") };
    let listed = Command::new("tar").arg("-tzf").arg(backup).output().unwrap().stdout;
    let listed = String::from_utf8(listed).unwrap();
    assert!(["./src/a.rs", "./src/old/x y.rs", "./notes.txt"].iter().all(|f| listed.contains(f)), "{listed}");

    let (ok, said) = update(&root, &dir, "");
    assert!(ok && said.contains("Already up to date"), "{said}");
    // Only a file to remove is a reason to ask, too
    fs::write(dir.join("src/a.rs"), MODULE).unwrap();
    let (ok, said) = update(&root, &dir, "n\n");
    assert!(ok && said.contains("  src/a.rs\n") && said.contains("Nothing changed") && !said.contains("differs"), "{said}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn nothing_is_removed_without_a_yes_or_a_backup() {
    let (root, dir) = folders("no");
    let (ok, said) = update(&root, &dir, "\n");
    assert!(ok && said.contains("Nothing changed"), "{said}");
    assert!(dir.join("src/a.rs").is_file() && !dir.join("src/a").exists() && backups(&root).is_empty());
    // tar fails on what it cannot read, unless this is root
    use std::os::unix::fs::PermissionsExt;
    let secret = dir.join("secret");
    fs::write(&secret, "x").unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&secret).is_err() {
        let (ok, said) = update(&root, &dir, "y\n");
        assert!(!ok && dir.join("src/a.rs").is_file() && !dir.join("src/a").exists(), "{said}");
    }
    fs::remove_dir_all(root).unwrap();
}
