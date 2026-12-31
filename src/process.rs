//! Starting other programs from a GUI, also to open a web page or a folder.

use crate::config;
use reqwest::Url;
use std::env::{self, consts::EXE_EXTENSION};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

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

/// How long an opener may take to say that it failed. It may also run for as long as the
/// browser it started, so one that takes longer has worked.
const OPEN_TIMEOUT: Duration = Duration::from_secs(3);

/// `url` if it is a web page. It is from a web page itself, and anything else could start a program.
fn web_page(url: &str) -> Result<Url, String> {
    let url = Url::parse(url).map_err(|_| "Not opened: the link is not valid")?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        other => Err(format!("Not opened: the link is no web page, but {other}:")),
    }
}

/// Open the page at `url` in the browser
pub async fn open_page(url: &str) -> Result<(), String> {
    // As it was parsed, which leaves no quotes or spaces in it
    let url = web_page(url)?;
    open(opener(url.as_str().as_ref())).await
}

/// Show a folder in the file manager. Anything but a folder is refused, as it could be started.
pub async fn open_folder(folder: PathBuf) -> Result<(), String> {
    let path = folder.clone();
    // The drive may sleep
    let there = tokio::task::spawn_blocking(move || path.is_dir()).await.unwrap_or(false);
    if !there {
        return Err(format!(
            "{} is no longer here (moved, or deleted after a sync), or was not made yet",
            config::short(&folder)
        ));
    }
    open(opener(folder.as_os_str())).await
}

/// The system's own program to open `target` with. No shell reads that.
#[cfg(windows)]
fn opener(target: &OsStr) -> Command {
    use std::os::windows::process::CommandExt;
    let mut command = Command::new("explorer");
    // It takes a comma outside of quotes for the end. Neither a path nor a parsed URL has quotes.
    let mut quoted = OsString::from("\"");
    quoted.push(target);
    quoted.push("\"");
    command.raw_arg(quoted);
    command
}

#[cfg(target_os = "macos")]
fn opener(target: &OsStr) -> Command {
    let mut command = Command::new("open");
    // A folder named "x.app" would be started
    if std::path::Path::new(target).is_absolute() {
        command.args(["-a", "Finder"]);
    }
    command.arg(target);
    command
}

#[cfg(not(any(windows, target_os = "macos")))]
fn opener(target: &OsStr) -> Command {
    let mut command = Command::new("xdg-open");
    command.arg(target);
    leave_appimage(&mut command, env::var_os("APPDIR"), env::var_os("LD_LIBRARY_PATH"));
    command
}

/// Keep what an AppImage set for itself from the programs of the system, which would load its
/// libraries. That of baxter sets no library path, but it may be started from another one.
#[cfg(not(any(windows, target_os = "macos")))]
fn leave_appimage(command: &mut Command, dir: Option<OsString>, libraries: Option<OsString>) {
    let Some(dir) = dir.filter(|dir| !dir.is_empty()) else { return };
    for name in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
        command.env_remove(name);
    }
    if let Some(libraries) = libraries {
        let own = env::split_paths(&libraries).filter(|path| !path.as_os_str().is_empty() && !path.starts_with(&dir));
        match env::join_paths(own) {
            Ok(own) if !own.is_empty() => command.env("LD_LIBRARY_PATH", own),
            _ => command.env_remove("LD_LIBRARY_PATH"),
        };
    }
}

async fn open(mut command: Command) -> Result<(), String> {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // Ctrl+C in the terminal of baxter must not close the browser
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let name = command.get_program().to_string_lossy().into_owned();
    // Not killed when dropped: it may be the browser by then
    let mut child = tokio::process::Command::from(command).spawn().map_err(|e| format!("Cannot start {name}: {e}"))?;
    match tokio::time::timeout(OPEN_TIMEOUT, child.wait()).await {
        // `explorer` ends with 1 also when it worked
        Ok(Ok(status)) if !status.success() && !cfg!(windows) => Err(format!("{name} could not open it ({status})")),
        _ => Ok(()),
    }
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

    #[test]
    fn only_web_pages_are_opened() {
        for url in ["https://getcomics.org/dc/saga-1/?a=b&c=d", "http://getcomics.org/"] {
            assert_eq!(web_page(url).unwrap().as_str(), url);
        }
        for url in [
            "file:///usr/bin/true",
            "javascript:alert(1)",
            "smb://nas/comics",
            "ms-settings:privacy",
            "C:\\Windows\\notepad.exe",
            "/usr/bin/true",
            "--help",
            "https://",
            "",
        ] {
            assert!(web_page(url).is_err(), "{url}");
        }
        // What could end an argument is encoded
        let odd = web_page("https://getcomics.org/a\" b?c=\" d#\" e").unwrap();
        assert!(!odd.as_str().contains(['"', ' ']), "{odd}");
    }

    #[tokio::test]
    async fn a_folder_that_is_gone_is_said_and_a_file_is_not_opened() {
        let dir = temp_dir();
        let file = dir.join("a.cbz");
        std::fs::write(&file, "").unwrap();
        for path in [dir.join("gone"), file] {
            assert!(open_folder(path).await.unwrap_err().contains("no longer here"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_opener_that_fails_is_said() {
        assert!(open(Command::new("/nonexistent/open")).await.unwrap_err().starts_with("Cannot start"));
        assert!(open(Command::new("false")).await.unwrap_err().contains("could not open it"));
        assert_eq!(open(Command::new("true")).await, Ok(()));
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn programs_get_nothing_of_an_appimage() {
        let libraries = |dir: Option<&str>, path: &str| {
            let mut command = Command::new("true");
            leave_appimage(&mut command, dir.map(Into::into), Some(path.into()));
            let set: Vec<_> = command.get_envs().map(|(k, v)| (k.to_owned(), v.map(OsStr::to_owned))).collect();
            set.into_iter().find(|(name, _)| name == "LD_LIBRARY_PATH").map(|(_, value)| value)
        };
        // None is as it was, Some(None) is removed
        assert_eq!(libraries(None, "/opt/lib"), None);
        assert_eq!(libraries(Some("/tmp/.mount_x"), "/tmp/.mount_x/usr/lib"), Some(None));
        assert_eq!(libraries(Some("/tmp/.mount_x"), "/tmp/.mount_x/usr/lib:/opt/lib"), Some(Some("/opt/lib".into())));
    }
}
