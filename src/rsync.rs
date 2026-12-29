//! Pushing finished downloads elsewhere with the system `rsync`.

use crate::config::{self, AppConfig};
use crate::ownership::date;
use crate::process;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::process::Command;

/// Fail instead of waiting for a password or a host key to be confirmed
const BATCH_SSH: &str = "ssh -o BatchMode=yes -o ConnectTimeout=10";

/// Give up on a server that went silent, in seconds: the other syncs wait for this one
const IO_TIMEOUT: &str = "--timeout=300";

/// Where a finished download stands
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub enum SyncState {
    #[default]
    None,
    Queued,
    Syncing,
    Synced,
    /// Why, in one line
    Failed(String),
}

#[derive(Debug, PartialEq)]
enum Kind {
    Local,
    /// `host:path`, over a remote shell
    Ssh,
    /// `rsync://` or `host::module`, where a remote shell means something else
    Daemon,
}

/// As rsync reads it: remote if there is a `:` before the first `/`
fn kind(destination: &str) -> Kind {
    if destination.starts_with("rsync://") {
        return Kind::Daemon;
    }
    let host = destination.split('/').next().unwrap_or_default();
    let host = host.split_once('@').filter(|(user, _)| !user.contains(':')).map_or(host, |(_, host)| host);
    // The colons within "[fe80::1]" are part of the address
    let host = host.strip_prefix('[').and_then(|h| h.split_once(']')).map_or(host, |(_, rest)| rest);
    match host.split_once(':') {
        None => Kind::Local,
        Some((_, rest)) if rest.starts_with(':') => Kind::Daemon,
        Some(_) => Kind::Ssh,
    }
}

/// Whether it is a directory of this machine
pub fn is_local(destination: &str) -> bool {
    kind(destination) == Kind::Local
}

/// The extra arguments, split as a shell would
pub fn split_args(extra: &str) -> Result<Vec<String>, String> {
    shlex::split(extra).ok_or_else(|| "Unbalanced quote or trailing backslash in the rsync arguments".into())
}

/// `-e`, also inside a cluster like `-ze`, or `--rsh`
fn sets_shell(arg: &str) -> bool {
    match arg.strip_prefix("--") {
        Some(long) => long == "rsh" || long.starts_with("rsh="),
        None => arg.strip_prefix('-').is_some_and(|short| short.chars().take_while(char::is_ascii_alphabetic).any(|c| c == 'e')),
    }
}

/// `file` as `./…` from `root`, which `--relative` recreates at the destination
fn relative(root: &Path, file: &Path) -> Option<PathBuf> {
    let rest = file.strip_prefix(root).ok()?;
    // A ".." left in the rest would lead out of the destination
    let inside = rest.components().all(|c| matches!(c, Component::Normal(_)));
    // With "/" also on Windows, where rsync knows no other separator
    let mut path = OsString::from(".");
    for part in rest.components() {
        path.push("/");
        path.push(part);
    }
    (inside && !rest.as_os_str().is_empty()).then(|| path.into())
}

/// The directory to send `files` from: `configured`, the download root, unless
/// one was saved elsewhere, and then `own`, the directory of that download
pub fn root(configured: PathBuf, own: PathBuf, files: &[PathBuf]) -> PathBuf {
    if files.iter().all(|f| relative(&configured, f).is_some()) { configured } else { own }
}

/// What a file at the destination is renamed with before another takes its name, from
/// seconds since 1970, in UTC
fn backup_suffix(seconds: u64) -> String {
    let (hour, minute, second) = (seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);
    format!(".bak-{}-{hour:02}{minute:02}{second:02}", date(seconds).replace('-', ""))
}

/// Make a run compare the files by their contents and change nothing. It prints a line for
/// each that [`arrived`] reads. These come last, to win over the user's own arguments.
const COMPARE: [&str; 4] = ["--dry-run", "--checksum", "-ii", "--out-format=%i/%n"];

/// What every run needs to reach `destination`, and the user's own arguments
fn connection(destination: &str, extra: &str) -> Result<Vec<OsString>, String> {
    let extra = split_args(extra)?;
    let mut args: Vec<OsString> = Vec::new();
    if kind(destination) != Kind::Local {
        args.push(IO_TIMEOUT.into());
    }
    if kind(destination) == Kind::Ssh && !extra.iter().any(|a| sets_shell(a)) {
        args.extend(["-e".into(), BATCH_SSH.into()]);
    }
    args.extend(extra.into_iter().map(OsString::from));
    Ok(args)
}

/// The arguments of one run, which only compares if `compare` is set; `files` are relative to
/// its directory. The local files are never left to `--remove-source-files`: the openrsync of
/// macOS, on either side, mixes up which file has arrived, and deletes ones that have not.
fn arguments(config: &AppConfig, files: &[PathBuf], compare: bool) -> Result<Vec<OsString>, String> {
    let destination = config.rsync_destination.trim();
    // What is there may be the only copy of another comic that had the same name
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let suffix = format!("--suffix={}", backup_suffix(now));
    let mut args: Vec<OsString> = vec!["-aR".into(), "--backup".into(), suffix.into()];
    args.extend(connection(destination, &config.rsync_extra_args)?);
    if compare {
        args.extend(COMPARE.map(OsString::from));
    }
    args.push("--".into());
    args.extend(files.iter().map(|f| f.clone().into_os_string()));
    args.push(match kind(destination) {
        // No shell expands "~" here, and a relative path would start at the download root
        Kind::Local => config::absolute(destination).into_os_string(),
        _ => destination.into(),
    });
    Ok(args)
}

/// The last line of `stderr` that says what went wrong, not only that something did
fn reason(stderr: &str) -> Option<&str> {
    let lines = || stderr.lines().rev().map(str::trim).filter(|l| !l.is_empty());
    lines()
        .find(|l| !l.starts_with("rsync error:") && !l.starts_with("rsync: connection unexpectedly closed"))
        .or_else(|| lines().next())
}

/// Make a daemon that wants a password refuse at once: without the variable, rsync
/// asks on the terminal, whatever its stdin is. `current` is the user's own value.
fn never_ask(command: &mut Command, current: Option<&OsStr>) {
    if current.is_none() {
        command.env("RSYNC_PASSWORD", "");
    }
}

/// The path with each `\#` and three octal digits, as rsync prints some bytes, as that byte
fn unescape(path: &[u8]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(path.len());
    let mut rest = path;
    while let Some((&first, after)) = rest.split_first() {
        let byte = rest.strip_prefix(b"\\#").and_then(|r| r.get(..3)).and_then(|digits| {
            let digits = std::str::from_utf8(digits).ok().filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?;
            u8::from_str_radix(digits, 8).ok()
        });
        plain.push(byte.unwrap_or(first));
        rest = if byte.is_some() { &rest[5..] } else { after };
    }
    plain
}

/// The files that a run with [`COMPARE`] found the same at the destination. One that the
/// user's arguments leave out has no line.
fn arrived(output: &[u8]) -> HashSet<Vec<u8>> {
    let lines = output.split(|b| *b == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l));
    let same = lines.filter(|line| line.starts_with(b".f"));
    // What differs is told in letters, so that the first "/" is that of the format
    let paths = same.filter_map(|line| line.iter().position(|b| *b == b'/').map(|at| &line[at + 1..]));
    paths.map(|path| unescape(path.strip_prefix(b"./").unwrap_or(path))).collect()
}

/// What it printed
async fn run(mut command: Command) -> Result<Vec<u8>, String> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    process::hide_console(command.as_std_mut());
    let output = command.output().await.map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => "rsync is not installed".to_string(),
        _ => format!("Cannot run rsync: {e}"),
    })?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(reason(&stderr).map_or_else(|| format!("rsync failed, {}", output.status), str::to_string))
}

/// Remove the folders that `files` leave empty, up to but not including `root`
fn prune(root: &Path, files: &[PathBuf]) {
    for file in files {
        for folder in file.ancestors().skip(1).take_while(|f| *f != root && f.starts_with(root)) {
            // Only ever removes an empty one
            if std::fs::remove_dir(folder).is_err() {
                break;
            }
        }
    }
}

/// What the name of a [`Probe`] starts with
const PROBE: &str = "baxter-same-check-";

/// An empty file that shows whether its folder is also the destination. Removed when dropped.
struct Probe(PathBuf);

impl Probe {
    fn create(path: PathBuf) -> io::Result<Self> {
        let file = File::create_new(&path)?;
        let probe = Self(path);
        // Where it is shared, it must be seen there too
        config::sync(&file)?;
        Ok(probe)
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `path`, below the folder that is listed, as an rsync filter that matches only that and `end`,
/// which may have wildcards
fn literal(path: &str, end: &str) -> String {
    // A backslash stands for itself, unless there is something to escape
    let wild = [path, end].iter().any(|part| part.contains(['*', '?', '[']));
    let escaped = path.chars().flat_map(|c| (wild && matches!(c, '*' | '?' | '[' | '\\')).then_some('\\').into_iter().chain([c]));
    std::iter::once('/').chain(escaped).chain(end.chars()).collect()
}

/// `destination` with what makes rsync list what is in it
fn inside(destination: &str) -> OsString {
    match kind(destination) {
        Kind::Local => config::absolute(destination).join("").into(),
        // The home directory there, not "/"
        Kind::Ssh if destination.ends_with(':') => format!("{destination}./").into(),
        _ => format!("{}/", destination.trim_end_matches('/')).into(),
    }
}

/// Fails unless the destination is seen to be apart from the folders of `sent`, which are files
/// relative to `root` that arrived there. It may be the same folder by another way, such as over
/// SSH to the server that the download directory is mounted from. Each file is then the same as
/// "its copy", and deleting it would delete the only one. What this cannot tell is a mount that
/// uploads later, such as one of rclone with a write cache: the probe is not there yet then.
async fn check_apart(config: &AppConfig, root: &Path, sent: &[&str]) -> Result<(), String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    // One file of each folder, which has to be listed too: a listing that leaves it out says nothing
    let folders: BTreeMap<&str, &str> =
        sent.iter().map(|file| (file.rsplit_once('/').map_or("", |(dir, _)| dir), *file)).collect();
    let mut shown = BTreeSet::new();
    let mut probes = Vec::new();
    for (folder, file) in &folders {
        let ends = folder.match_indices('/').map(|(at, _)| at).chain((!folder.is_empty()).then_some(folder.len()));
        shown.extend(ends.map(|end| literal(&folder[..end], "/")));
        shown.insert(literal(file, ""));
        let inside = |name: &str| if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") };
        // That of an earlier run says the same, if the listing is an old one that was kept
        shown.insert(literal(&inside(PROBE), "*"));
        // Named as a comic, as a server may hide what is not, or what starts with a dot
        let extension = Path::new(file).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let probe = inside(&format!("{PROBE}{}-{now}{extension}", std::process::id()));
        probes.push(
            Probe::create(root.join(probe)).map_err(|e| format!("cannot check that the destination is another folder: {e}"))?,
        );
    }

    let destination = config.rsync_destination.trim();
    let mut command = Command::new(process::program("rsync"));
    // Before the user's own arguments, as the first filter that matches counts
    command.args(["--list-only", "-r"]).args(shown.iter().map(|path| format!("--include={path}"))).arg("--exclude=*");
    command.args(connection(destination, &config.rsync_extra_args)?).arg("--").arg(inside(destination)).current_dir(root);
    never_ask(&mut command, std::env::var_os("RSYNC_PASSWORD").as_deref());
    let listed = run(command).await.map_err(|e| format!("cannot check that the destination is another folder: {e}"))?;
    drop(probes);

    let lines: Vec<Vec<u8>> = listed.split(|b| *b == b'\n').map(|l| unescape(l.strip_suffix(b"\r").unwrap_or(l))).collect();
    if lines.iter().any(|line| line.windows(PROBE.len()).any(|part| part == PROBE.as_bytes())) {
        return Err("the destination is the same folder, so there is no other copy".into());
    }
    match folders.values().find(|file| !lines.iter().any(|line| line.ends_with(format!(" {file}").as_bytes()))) {
        Some(file) => Err(format!("cannot check that the destination is another folder: {file} is not listed there")),
        None => Ok(()),
    }
}

/// Send `files`, all under `root`, to the configured destination
pub async fn sync(config: &AppConfig, root: &Path, files: &[PathBuf]) -> Result<(), String> {
    // A retry after only some were sent and deleted finds those gone
    let present: Vec<&PathBuf> = files.iter().filter(|f| f.exists()).collect();
    if present.is_empty() {
        return Err("The local files are gone".into());
    }
    let relative = present
        .iter()
        .map(|file| relative(root, file).ok_or_else(|| format!("{} is outside {}", file.display(), root.display())))
        .collect::<Result<Vec<_>, _>>()?;
    let destination = config.rsync_destination.trim();
    // It may have been cleared since this was queued, and rsync could take "" for here
    if destination.is_empty() {
        return Err("No rsync destination is set".into());
    }
    // It would delete them before anything is checked
    if config.rsync_delete_local && split_args(&config.rsync_extra_args)?.iter().any(|a| a.starts_with("--remove-s")) {
        return Err("Not with --remove-source-files: baxter deletes the local files itself, once they were checked".into());
    }
    // Onto itself, deleting what arrived would delete the only copy
    if kind(destination) == Kind::Local {
        let real = |path: &Path| std::fs::canonicalize(path).ok();
        let target = real(&config::absolute(destination));
        if target.is_some() && target == real(root) {
            return Err("The rsync destination is the download directory".into());
        }
    }
    let rsync = |compare| {
        let mut command = Command::new(process::program("rsync"));
        command.args(arguments(config, &relative, compare)?).current_dir(root);
        never_ask(&mut command, std::env::var_os("RSYNC_PASSWORD").as_deref());
        Ok::<_, String>(run(command))
    };
    rsync(false)?.await?;
    if config.rsync_delete_local {
        let compared =
            rsync(true)?.await.map_err(|e| format!("Sent, but the local files are kept, as checking them failed: {e}"))?;
        let arrived = arrived(&compared);
        let names = relative.iter().map(|file| plain(file)).filter(|name| arrived.contains(*name));
        let sent: Result<Vec<&str>, _> = names.map(std::str::from_utf8).collect();
        let sent = sent.map_err(|_| "Sent, but the local files are kept, as a name is not UTF-8")?;
        if !sent.is_empty() {
            check_apart(config, root, &sent).await.map_err(|e| format!("Sent, but the local files are kept: {e}"))?;
        }
        remove_arrived(root, &relative, &arrived)?;
        prune(root, files);
    }
    Ok(())
}

/// A path that `relative` made, as [`arrived`] has it
fn plain(file: &Path) -> &[u8] {
    let name = file.as_os_str().as_encoded_bytes();
    name.strip_prefix(b"./").unwrap_or(name)
}

/// Delete those of `files`, relative to `root`, that have `arrived`. An error if any is kept.
fn remove_arrived(root: &Path, files: &[PathBuf], arrived: &HashSet<Vec<u8>>) -> Result<(), String> {
    let mut kept = 0;
    for file in files {
        if !arrived.contains(plain(file)) {
            kept += 1;
        } else if let Err(e) = std::fs::remove_file(root.join(file)) {
            return Err(format!("Sent, but cannot delete {}: {e}", file.display()));
        }
    }
    match kept {
        0 => Ok(()),
        _ => Err(format!("{kept} of {} files are not the same at the destination, and are kept here", files.len())),
    }
}

/// Send the files of one download; `own` is the directory it was saved under
pub async fn push(config: &AppConfig, own: PathBuf, files: &[PathBuf]) -> Result<(), String> {
    let root = root(config.output_path(), own, files);
    sync(config, &root, files).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::tests::temp_dir;

    fn config(destination: &str, extra: &str, delete: bool) -> AppConfig {
        AppConfig {
            rsync_destination: destination.into(),
            rsync_extra_args: extra.into(),
            rsync_delete_local: delete,
            ..AppConfig::default()
        }
    }

    fn args(config: &AppConfig) -> Vec<String> {
        let files = ["./Void Rivals (2023)/issue 1.cbz".into()];
        arguments(config, &files, false).unwrap().into_iter().map(|a| a.into_string().unwrap()).collect()
    }

    #[test]
    fn relative_paths_keep_the_series_folder() {
        let root = Path::new("/comics");
        let file = Path::new("/comics/Void Rivals (2023)/issue.cbz");
        assert_eq!(relative(root, file).unwrap().to_str(), Some("./Void Rivals (2023)/issue.cbz"));
        assert_eq!(relative(root, Path::new("/elsewhere/issue.cbz")), None);
        assert_eq!(relative(root, root), None);
        assert_eq!(relative(root, Path::new("/comics/../other/issue.cbz")), None);
    }

    #[tokio::test]
    async fn series_folder_packs_reach_the_arguments() {
        use crate::archive::tests::zip_of;
        use crate::download::{Lookup, Outcome, tests as downloads};
        for staged in [false, true] {
            let base = temp_dir();
            let out = base.join("out");
            let series = out.join("Saga (2012)");
            std::fs::create_dir_all(&series).unwrap();
            std::fs::write(series.join("old.cbz"), "0").unwrap();
            let zip = zip_of(&[("One.cbz", b"1"), ("extra/Two.cbz", b"2")]);
            let (vine, _) = crate::comicvine::tests::mock("200 OK").await;

            // Looked up, pre-filled by `D`, typed outside, and typed by way of ".."
            for (typed, prefilled, sent) in [
                (out.clone(), false, "./Saga (2012)/"),
                (series.clone(), true, "./Saga (2012)/"),
                (base.join("elsewhere"), false, "./p/"),
                (out.join("../dotted"), false, "./p/"),
            ] {
                let mut options = downloads::into_dir(&typed);
                options.config.use_local_staging = staged;
                options.config.staging_dir = base.join("stage").to_str().unwrap().into();
                let looked_up = typed == out;
                options.series = looked_up.then(|| Lookup { vine: vine.clone(), hint: None });
                options.folder = prefilled.then(String::new);
                let Outcome::Saved(saved) = downloads::download_with("p.zip", &zip, &options).await.unwrap() else {
                    panic!("not saved")
                };

                let from = root(out.clone(), options.config.output_path(), &saved.paths);
                let files: Vec<PathBuf> = saved.paths.iter().map(|f| relative(&from, f).unwrap()).collect();
                let args = arguments(&config("s:/c", "", true), &files, false).unwrap();
                let listed: Vec<_> = args.iter().skip_while(|a| *a != "--").skip(1).collect();
                let expected = [format!("{sent}One.cbz"), format!("{sent}extra/Two.cbz"), "s:/c".into()].map(OsString::from);
                assert_eq!(listed, expected.iter().collect::<Vec<_>>(), "{typed:?} {staged}");
            }
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn detects_remote_destinations() {
        for (destination, expected) in [
            ("server:/mnt/comics", Kind::Ssh),
            ("user@host:/comics/", Kind::Ssh),
            ("host:", Kind::Ssh),
            ("/mnt/comics", Kind::Local),
            ("~/comics", Kind::Local),
            ("/mnt/a:b", Kind::Local),
            ("./a:b", Kind::Local),
            ("host::module", Kind::Daemon),
            ("rsync://host/module", Kind::Daemon),
            ("user@[fe80::1]:/comics", Kind::Ssh),
            ("[2001:db8::1]:/comics", Kind::Ssh),
            ("[2001:db8::1]::module", Kind::Daemon),
            ("rsync://[2001:db8::1]/module", Kind::Daemon),
            // Brackets in a path are no address
            ("host:comics[1]", Kind::Ssh),
            ("host:a@[b]", Kind::Ssh),
        ] {
            assert_eq!(kind(destination), expected, "{destination}");
        }
    }

    #[test]
    fn builds_arguments() {
        let file = "./Void Rivals (2023)/issue 1.cbz";
        // A backup whether or not the local files are deleted
        for delete in [false, true] {
            let all = args(&config("s:/c", "", delete));
            assert_eq!(all[..2], ["-aR", "--backup"], "{delete}");
            assert!(all[2].starts_with("--suffix=.bak-"), "{all:?}");
            assert_eq!(all[3..], [IO_TIMEOUT, "-e", BATCH_SSH, "--", file, "s:/c"], "{delete}");
        }
        assert_eq!(args(&config("/c", "", true))[3..], ["--", file, super::config::absolute("/c").to_str().unwrap()]);
        assert_eq!(backup_suffix(1_798_243_200 + 3 * 3600 + 4 * 60 + 5), ".bak-20261226-030405");
        assert_eq!(
            args(&config("s:/c", r#"-e "ssh -p 2222" --bwlimit=100"#, false))[3..],
            [IO_TIMEOUT, "-e", "ssh -p 2222", "--bwlimit=100", "--", file, "s:/c"]
        );
        for own in ["--rsh=ssh", "--rsh ssh", "-zessh", "-ze ssh"] {
            assert!(!args(&config("s:/c", own, false)).contains(&BATCH_SSH.to_string()), "{own}");
        }
        assert!(args(&config("s:/c", "--exclude=x -z", false)).contains(&BATCH_SSH.to_string()));
        assert!(!args(&config("s::m", "", false)).contains(&"-e".to_string()));
        let comparing = arguments(&config("/c", "--checksum-choice=md5", true), &[], true).unwrap();
        assert_eq!(comparing[3..8], [&["--checksum-choice=md5"][..], &COMPARE].concat());
        assert!(arguments(&config("s:/c", "-e \"ssh", false), &[], false).is_err());
        let home = dirs::home_dir().unwrap().join("c").display().to_string();
        assert_eq!(args(&config("~/c", "", false)).last(), Some(&home));
    }

    #[cfg(unix)]
    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn a_missing_password_is_empty_and_a_set_one_is_kept() {
        for (current, expected) in [(None, Some(OsStr::new(""))), (Some(OsStr::new("mine")), None)] {
            let mut command = Command::new("rsync");
            never_ask(&mut command, current);
            // What is not changed here, rsync inherits
            let changed = command.as_std().get_envs().find(|(name, _)| *name == "RSYNC_PASSWORD");
            assert_eq!(changed.and_then(|(_, value)| value), expected);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reports_why_a_run_failed() {
        assert_eq!(run(shell("echo chatter; exit 0")).await, Ok(b"chatter\n".to_vec()));
        let failed = "echo 'Permission denied (publickey).' >&2; \
                      echo 'rsync: connection unexpectedly closed (0 bytes)' >&2; \
                      echo 'rsync error: unexplained error (code 255)' >&2; exit 255";
        assert_eq!(run(shell(failed)).await, Err("Permission denied (publickey).".into()));
        assert!(run(shell("exit 3")).await.unwrap_err().contains('3'));
        let missing = Command::new("/nonexistent/rsync");
        assert_eq!(run(missing).await, Err("rsync is not installed".into()));
    }

    #[tokio::test]
    async fn refuses_to_sync_onto_the_download_directory() {
        let root = temp_dir();
        let file = root.join("a.cbz");
        std::fs::write(&file, "a").unwrap();
        let onto = config(root.to_str().unwrap(), "", true);
        assert!(sync(&onto, &root, std::slice::from_ref(&file)).await.is_err());
        assert!(file.exists());
        assert!(sync(&config("", "", true), &root, std::slice::from_ref(&file)).await.is_err());
        let gone = [root.join("gone.cbz")];
        assert_eq!(sync(&onto, &root, &gone).await, Err("The local files are gone".into()));
        std::fs::remove_dir_all(root).unwrap();
    }

    // An rsync on Windows would read "C:\…" as a host
    #[cfg(unix)]
    #[tokio::test]
    async fn a_comic_of_the_same_name_does_not_replace_the_only_copy() {
        if std::process::Command::new("rsync").arg("--version").output().is_err() {
            return;
        }
        for delete in [false, true] {
            let (root, there) = (temp_dir(), temp_dir());
            let config = config(there.to_str().unwrap(), "", delete);
            let file = root.join("Saga/Saga.cbz");
            for content in ["one", "another"] {
                std::fs::create_dir_all(root.join("Saga")).unwrap();
                std::fs::write(&file, content).unwrap();
                sync(&config, &root, std::slice::from_ref(&file)).await.unwrap();
                assert_eq!(file.exists(), !delete);
            }
            if !delete {
                // Sent again unchanged, it needs no other backup
                sync(&config, &root, std::slice::from_ref(&file)).await.unwrap();
            }
            let found = crate::archive::tests::files_in(&there);
            assert_eq!(found[0], ("Saga/Saga.cbz".to_string(), b"another".to_vec()));
            assert!(found.len() == 2 && found[1].0.starts_with("Saga/Saga.cbz.bak-") && found[1].1 == b"one", "{found:?}");
            for dir in [root, there] {
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    /// The report of GNU rsync 3 and, with fewer letters, of openrsync
    #[test]
    fn only_what_is_the_same_has_arrived() {
        let report = b".d         /./\n.d       /A/\n<fcst....../A/differs.cbz\n<f+++++++/A/new.cbz\n\
            .f         /A/same.cbz\n.f..t..../ B/later.cbz\r\nsent 9 bytes\n.f         /\\#303\\#251 \\#x \\#999.cbz\n";
        let expected = ["A/same.cbz", " B/later.cbz", "\u{e9} \\#x \\#999.cbz"].map(|n| n.as_bytes().to_vec());
        assert_eq!(arrived(report), HashSet::from(expected));
    }

    /// What rsync leaves out by the user's arguments, it does without an error
    #[cfg(unix)]
    #[tokio::test]
    async fn only_what_arrived_is_deleted() {
        if std::process::Command::new("rsync").arg("--version").output().is_err() {
            return;
        }
        let (root, there) = (temp_dir(), temp_dir());
        let files = ["A/1.cbz", "B/2.cbz", "B/3 \u{e9}.cbz", "B/in/4.cbz"].map(|name| root.join(name));
        for (extra, left) in [("--exclude=2.cbz", &files[1..2]), ("--dry-run", &files[..]), ("", &[])] {
            for file in &files {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, format!("{extra}{}", file.display())).unwrap();
            }
            let result = sync(&config(there.to_str().unwrap(), extra, true), &root, &files).await;
            let kept: Vec<_> = files.iter().filter(|f| f.exists()).collect();
            assert_eq!(kept, left.iter().collect::<Vec<_>>(), "{extra}: {result:?}");
            assert_eq!(result.is_err(), !left.is_empty(), "{extra}: {result:?}");
        }
        // One that cannot be put in place is kept, and the others stay for the next try
        for file in &files {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "new").unwrap();
        }
        std::fs::remove_file(there.join("B/2.cbz")).unwrap();
        std::fs::create_dir_all(there.join("B/2.cbz/taken")).unwrap();
        assert!(sync(&config(there.to_str().unwrap(), "", true), &root, &files).await.is_err());
        assert!(files.iter().all(|f| f.exists()));
        for dir in [root, there] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_listing_shows_only_what_is_asked_for() {
        assert_eq!(literal("Saga (2012)/1.cbz", ""), "/Saga (2012)/1.cbz");
        assert_eq!(literal("a\\b", ""), "/a\\b");
        assert_eq!(literal("in\\side/x-", "*"), "/in\\\\side/x-*");
        assert_eq!(literal("[a]*\\?", ""), "/\\[a]\\*\\\\\\?");
        for (destination, expected) in [
            ("nas:/comics", "nas:/comics/"),
            ("nas:/comics/", "nas:/comics/"),
            ("nas:", "nas:./"),
            ("nas:/", "nas:/"),
            ("nas::module", "nas::module/"),
            ("rsync://nas/module", "rsync://nas/module/"),
        ] {
            assert_eq!(inside(destination), expected);
        }
    }

    /// Stands for SSH: runs here what would run on the host. `list` is run instead of a listing.
    #[cfg(unix)]
    fn remote(dir: &Path, list: &str) -> String {
        let script = dir.join("remote");
        // The list is asked for with rsync as the sender, unlike all else
        let text = format!("shift\ncase \"$*\" in *--sender*) {list};; esac\nexec \"$@\"\n");
        std::fs::write(&script, text).unwrap();
        format!("-e 'sh {}'", script.display())
    }

    /// A server may hide files, and the user's arguments may leave some out
    #[cfg(unix)]
    #[tokio::test]
    async fn a_daemon_for_the_same_folder_is_told_whatever_it_hides() {
        // The openrsync of macOS cannot be the daemon
        let version = std::process::Command::new("rsync").arg("--version").output();
        if !version.is_ok_and(|v| v.stdout.starts_with(b"rsync  version")) {
            assert!(!cfg!(target_os = "linux") || std::env::var_os("CI").is_none(), "CI has to run this on Linux");
            return;
        }
        for (hides, extra) in [
            ("", ""),
            ("exclude = .*", ""),
            ("filter = + */ + *.cbz - *", ""),
            ("", "--min-size=1"),
            ("", "--exclude=.* --exclude=baxter*"),
        ] {
            let (root, tools) = (temp_dir(), temp_dir());
            let file = root.join("Saga/1.cbz");
            std::fs::create_dir(root.join("Saga")).unwrap();
            std::fs::write(&file, "comic").unwrap();
            let settings = format!("use chroot = no\n[comics]\npath = {}\nread only = no\n{hides}\n", root.display());
            std::fs::write(tools.join("rsyncd.conf"), settings).unwrap();
            let daemon = format!("exec rsync --server --daemon --config={}/rsyncd.conf .", tools.display());
            std::fs::write(tools.join("remote"), daemon).unwrap();
            let extra = format!("-e 'sh {}/remote' {extra}", tools.display());
            let result = sync(&config("nas::comics", &extra, true), &root, std::slice::from_ref(&file)).await;
            assert!(result.as_ref().is_err_and(|e| e.contains("the same folder")), "{hides} {extra}: {result:?}");
            assert_eq!(crate::archive::tests::files_in(&root).len(), 1, "{hides} {extra}");
            for dir in [root, tools] {
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    /// Each on its own, as the probe of one folder would speak for the others
    #[cfg(unix)]
    #[tokio::test]
    async fn the_same_folder_is_told_whatever_it_is_called() {
        if std::process::Command::new("rsync").arg("--version").output().is_err() {
            return;
        }
        for name in ["in\\side/2.cbz", "in\\[1]*?/2.cbz", "a/b\\/2.cbz", "Vol. 1/README", " a /\u{e9}.cbz", "3.cbz"] {
            let (root, there, tools) = (temp_dir(), temp_dir(), temp_dir());
            let file = root.join(name);
            for (to, same) in [(&root, true), (&there, false)] {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, "comic").unwrap();
                let config = config(&format!("nas:{}", to.display()), &remote(&tools, ":"), true);
                let result = sync(&config, &root, std::slice::from_ref(&file)).await;
                assert_eq!(result.as_ref().is_err_and(|e| e.contains("the same folder")), same, "{name}: {result:?}");
                assert_eq!((result.is_ok(), file.exists()), (!same, same), "{name}: {result:?}");
            }
            for dir in [root, there, tools] {
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rsync_never_deletes_by_itself() {
        let (root, there) = (temp_dir(), temp_dir());
        let file = root.join("a.cbz");
        std::fs::write(&file, "a").unwrap();
        let config = config(there.to_str().unwrap(), "--remove-source-files", true);
        assert!(sync(&config, &root, std::slice::from_ref(&file)).await.is_err());
        assert!(file.exists() && std::fs::read_dir(&there).unwrap().next().is_none());
        for dir in [root, there] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn files_are_deleted_only_if_the_destination_is_another_folder() {
        if std::process::Command::new("rsync").arg("--version").output().is_err() {
            return;
        }
        // As the destination, whether the files stay, and what is said
        for (same, list, delete, said) in [
            (true, ":", true, Some("the same folder")),
            (false, ":", true, None),
            (false, "exit 9", true, Some("cannot check")),
            // It lists another folder than the files went to
            (false, "mkdir -p \"$0.d\"; exec $(echo \"$*\" | sed \"s#[^ ]*\\$#$0.d/#\")", true, Some("is not listed there")),
            (true, "exit 9", false, None),
        ] {
            let (root, there, tools) = (temp_dir(), temp_dir(), temp_dir());
            let files = ["Saga [1] (2012)/\u{e9} 1.cbz", "in\\side/2.cbz", "3.cbz"].map(|name| root.join(name));
            for file in &files {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, "comic").unwrap();
            }
            // By another way, which leads to the same place
            let to = if same { &root } else { &there };
            let config = config(&format!("nas:{}", to.display()), &remote(&tools, list), delete);
            let result = sync(&config, &root, &files).await;
            let case = format!("{same} {list} {delete}: {result:?}");
            match said {
                Some(said) => assert!(result.as_ref().is_err_and(|e| e.contains(said)), "{case}"),
                None => assert_eq!(result, Ok(()), "{case}"),
            }
            let left: Vec<_> = crate::archive::tests::files_in(&root).into_iter().map(|(name, _)| name).collect();
            // No probe either way
            assert_eq!(left.len(), if delete && said.is_none() { 0 } else { files.len() }, "{case}: {left:?}");
            if !same {
                assert_eq!(crate::archive::tests::files_in(&there).len(), files.len(), "{case}");
            }
            for dir in [root, there, tools] {
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[test]
    fn prunes_only_empty_folders_under_the_root() {
        let root = temp_dir();
        let [gone, kept] = ["Gone (2023)", "Kept (2024)"].map(|name| root.join(name));
        std::fs::create_dir_all(gone.join("inner")).unwrap();
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::write(kept.join("other.cbz"), "x").unwrap();
        prune(&root, &[gone.join("inner/a.cbz"), kept.join("b.cbz")]);
        assert!(!gone.exists() && kept.exists() && root.exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
