//! Finds the version to show, and gives the .exe its icon and details.

use std::path::Path;
use std::process::Command;

#[path = "src/version.rs"]
mod version;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/baxter.ico");
    println!("cargo:rerun-if-env-changed=BAXTER_VERSION");
    println!("cargo:rustc-env=BAXTER_VERSION={}", shown_version());
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("assets/baxter.ico")
        .set("ProductName", "baxter")
        // The name that the Task Manager shows
        .set("FileDescription", "baxter")
        .set("LegalCopyright", "GPL-2.0")
        .compile()
        .expect("cannot add the icon and details to the .exe");
}

/// `BAXTER_VERSION` if it is set, else what git says, else the version in Cargo.toml
fn shown_version() -> String {
    if let Ok(set) = std::env::var("BAXTER_VERSION")
        && !set.is_empty()
    {
        return set;
    }
    // Sources unpacked inside another repository, as packagers do, are not to get its version.
    // In a worktree, `.git` is a file.
    let described = Path::new(".git").exists().then(|| {
        watch_git();
        git(&["describe", "--tags", "--always", "--dirty"])
    });
    version::shown(described.flatten().as_deref(), env!("CARGO_PKG_VERSION"))
}

/// Have cargo run this again after a commit, a checkout or a new tag. An edit to a file is
/// not noticed, so `-dirty` can be missing or left over until then: watching every file
/// would run this, and so build the crate, also when nothing that is compiled changed.
fn watch_git() {
    let branch = git(&["symbolic-ref", "--quiet", "HEAD"]);
    // The reflog also tells of a commit on a branch that is only in packed-refs so far
    let names = ["HEAD", "logs/HEAD", "packed-refs", "refs/tags"];
    for name in names.into_iter().chain(branch.as_deref()) {
        // Cargo would run this on every build for a path that does not exist
        if let Some(path) = git(&["rev-parse", "--git-path", name])
            && Path::new(&path).exists()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
}

/// What git prints, or `None` if it is missing or fails
fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    let printed = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| printed.trim().to_owned())
}
