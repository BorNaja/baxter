//! Downloads one file over several connections. Each fetches a part of it and writes that straight
//! to its place in the `.part` file, which so has holes until the end. What is there is noted in a
//! sidecar file: without that, the length of a `.part` file is how much of it is there.

use crate::config::{self, MAX_SEGMENTS};
use crate::download::{DownloadEvent, IDLE_INTERVAL, PROGRESS_INTERVAL, SITE_REFERER, SNIFF_LEN, SpeedLimit, looks_like_html};
use anyhow::{Context, Result};
use futures_util::{StreamExt, stream::FuturesUnordered};
use reqwest::header::{CONTENT_RANGE, ETAG, HeaderMap, HeaderName, LAST_MODIFIED, RANGE, REFERER, RETRY_AFTER};
use reqwest::{Client, Response, StatusCode, Url};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, watch};
use tokio::task::{JoinHandle, spawn_blocking};

/// How often what came in is made sure to be on disk, and noted
const SAVE_INTERVAL: Duration = if cfg!(test) { Duration::from_millis(20) } else { Duration::from_secs(2) };
/// After this long without trouble, one more connection is tried again
const REGROW: Duration = Duration::from_secs(20);
/// How often in a row the last connection may fail before the mirror has
const MAX_STRIKES: u32 = 3;
/// How often a server may refuse a connection, though it had as many before, until it gets fewer:
/// it may not have noticed yet that one was closed
const GRACE: u32 = 2;
/// The longest a server can ask to wait
const MAX_WAIT: Duration = Duration::from_secs(30);
const VERSION: u32 = 1;

/// When to split a file. Only tests change it.
#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    /// A smaller file is a single stream
    pub min_size: u64,
    /// What is left of a part is only split if it is more than this
    pub min_split: u64,
    /// The first wait after a connection failed; it doubles each time
    pub backoff: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self { min_size: 16 << 20, min_split: 4 << 20, backoff: Duration::from_secs(1) }
    }
}

/// The server does not send the rest of a file that it began to send
#[derive(Debug)]
pub struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// Parts of a file, in order and apart from each other
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Ranges(Vec<(u64, u64)>);

impl Ranges {
    fn add(&mut self, mut start: u64, mut end: u64) {
        if start >= end {
            return;
        }
        // Those that it overlaps or touches
        let first = self.0.partition_point(|r| r.1 < start);
        let last = self.0.partition_point(|r| r.0 <= end);
        if first < last {
            start = start.min(self.0[first].0);
            end = end.max(self.0[last - 1].1);
        }
        self.0.splice(first..last, [(start, end)]);
    }

    fn len(&self) -> u64 {
        self.0.iter().map(|(start, end)| end - start).sum()
    }

    /// What is missing of `total` bytes
    fn holes(&self, total: u64) -> Self {
        let starts = std::iter::once(0).chain(self.0.iter().map(|r| r.1));
        let ends = self.0.iter().map(|r| r.0).chain([total]);
        Self(starts.zip(ends).filter(|(start, end)| start < end).collect())
    }
}

/// What tells two versions of a file apart that have the same size
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Validators {
    etag: Option<String>,
    last_modified: Option<String>,
}

impl Validators {
    pub fn of(headers: &HeaderMap) -> Self {
        let text = |name: HeaderName| headers.get(name).map(|v| String::from_utf8_lossy(v.as_bytes()).trim().to_string());
        Self { etag: text(ETAG), last_modified: text(LAST_MODIFIED) }
    }

    /// Whether both can be of the same file. What only one of them has says nothing.
    pub fn agree(&self, other: &Self) -> bool {
        let bare = |tag: &str| tag.strip_prefix("W/").unwrap_or(tag).to_string();
        match (&self.etag, &other.etag, &self.last_modified, &other.last_modified) {
            (Some(ours), Some(theirs), ..) => bare(ours) == bare(theirs),
            (_, _, Some(ours), Some(theirs)) => ours == theirs,
            _ => true,
        }
    }
}

/// What is known of a `.part` file with holes
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sidecar {
    version: u32,
    /// The link that it was downloaded from
    pub url: String,
    /// The size of the whole file
    pub total: u64,
    #[serde(default)]
    pub validators: Validators,
    /// What is on disk for sure
    done: Ranges,
}

impl Sidecar {
    pub fn new(url: String, total: u64, validators: Validators) -> Self {
        Self { version: VERSION, url, total, validators, done: Ranges::default() }
    }

    /// To go on with the same file, from another link or a later answer
    pub fn from_now(&self, url: String, validators: Validators) -> Self {
        Self { url, validators, ..self.clone() }
    }

    pub fn path(part: &Path) -> PathBuf {
        let mut path = part.as_os_str().to_owned();
        path.push(".ranges");
        path.into()
    }

    /// That of `part`. None without one: the file then has no holes. An error is one that cannot be
    /// used: nothing is known of the file then, and its length says nothing.
    pub fn load(part: &Path) -> Option<Result<Self>> {
        let bytes = match std::fs::read(Self::path(part)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            bytes => bytes,
        };
        let read = || {
            let mut found: Self = serde_json::from_slice(&bytes?)?;
            anyhow::ensure!(found.version == VERSION && found.total > 0, "of another version");
            let length = part.metadata().map_or(0, |m| m.len()).min(found.total);
            // Not trusted to be in order, nor to fit a file that was cut off
            let mut done = Ranges::default();
            for (start, end) in found.done.0 {
                done.add(start, end.min(length));
            }
            found.done = done;
            Ok(found)
        };
        Some(read())
    }

    /// How many bytes are there
    pub fn there(&self) -> u64 {
        self.done.len()
    }

    /// Where the first bytes are missing
    pub fn first_hole(&self) -> Option<u64> {
        self.done.holes(self.total).0.first().map(|hole| hole.0)
    }

    fn save(&self, part: &Path) -> io::Result<()> {
        config::write_atomic(&Self::path(part), &serde_json::to_vec(self)?)
    }

    pub fn remove(part: &Path) {
        let _ = std::fs::remove_file(Self::path(part));
    }

    /// Empty `part`, so that it has no holes and needs no sidecar. In this order, as a crash must
    /// not leave holes that nothing tells of.
    pub fn start_over(part: &Path) -> io::Result<()> {
        if Self::path(part).symlink_metadata().is_ok() {
            config::sync(&File::create(part)?)?;
            std::fs::remove_file(Self::path(part))?;
        }
        Ok(())
    }
}

/// The first and the last byte of a partial answer, and the size of the whole if it is told
pub fn content_range(response: &Response) -> Option<(u64, u64, Option<u64>)> {
    let range = response.headers().get(CONTENT_RANGE)?.to_str().ok()?;
    let (range, size) = range.strip_prefix("bytes ")?.split_once('/')?;
    let (start, last) = range.split_once('-')?;
    let (start, last) = (start.trim().parse().ok()?, last.trim().parse().ok()?);
    (start <= last).then_some((start, last, size.trim().parse().ok()))
}

#[cfg(unix)]
fn write_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, bytes, offset)
}

#[cfg(windows)]
fn write_at(file: &File, mut bytes: &[u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        match std::os::windows::fs::FileExt::seek_write(file, bytes, offset) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => (bytes, offset) = (&bytes[n..], offset + n as u64),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The part of the file that one connection fetches
#[derive(Debug)]
struct Lane {
    /// What is not written yet, nor about to be
    next: u64,
    end: u64,
    /// How far its answer goes: to beyond `end`, if the rest was given to another
    reach: u64,
    /// It is to stop, as there are to be fewer
    retired: bool,
}

/// Who fetches what. A byte that is missing is in one lane or in one hole.
#[derive(Debug, Default)]
struct Board {
    lanes: BTreeMap<usize, Lane>,
    holes: Ranges,
    done: Ranges,
    /// The most connections that data came over at once
    peak: usize,
    /// The lanes that data came over
    flowing: Vec<usize>,
}

impl Board {
    fn open(&mut self, id: usize, part: Range<u64>) {
        self.lanes.insert(id, Lane { next: part.start, end: part.end, reach: part.end, retired: false });
    }

    /// Give `id` something to fetch: the largest hole, or else the second half of the largest lane
    fn take(&mut self, id: usize, min_split: u64) -> Option<Range<u64>> {
        let largest = (0..self.holes.0.len()).max_by_key(|n| self.holes.0[*n].1 - self.holes.0[*n].0);
        let part = if let Some(n) = largest {
            let (start, end) = self.holes.0.remove(n);
            start..end
        } else {
            let lane = self.lanes.values_mut().max_by_key(|l| l.end - l.next).filter(|l| l.end - l.next > min_split.max(1))?;
            let middle = lane.next + (lane.end - lane.next).div_ceil(2);
            let part = middle..lane.end;
            lane.end = middle;
            part
        };
        self.open(id, part.clone());
        Some(part)
    }

    /// Give `id` the part of a lane from `start` on, unless that is being written by now
    fn split(&mut self, id: usize, start: u64) -> bool {
        let Some(lane) = self.lanes.values_mut().find(|l| l.next < start && start < l.end) else { return false };
        let end = std::mem::replace(&mut lane.end, start);
        self.open(id, start..end);
        true
    }

    /// Where to write the next `length` bytes of `id`, and how many of them: the rest is another's
    fn claim(&mut self, id: usize, length: usize) -> (u64, usize) {
        let Some(lane) = self.lanes.get_mut(&id) else { return (0, 0) };
        let (offset, left) = (lane.next, lane.end - lane.next);
        let length = length as u64;
        if length > left {
            // Its stream is past the end by now, so it can never get back what was behind it
            lane.reach = lane.end;
        }
        lane.next += length.min(left);
        (offset, length.min(left) as usize)
    }

    /// What `id` claimed is written. Returns whether it has nothing left to do.
    fn wrote(&mut self, id: usize, offset: u64, length: usize) -> bool {
        self.done.add(offset, offset + length as u64);
        if !self.flowing.contains(&id) {
            self.flowing.push(id);
            self.peak = self.peak.max(self.flowing.len());
        }
        self.lanes.get(&id).is_none_or(|lane| lane.retired || lane.next >= lane.end)
    }

    /// `id` has ended. What it did not fetch goes back to the lane before it, if the answer of that
    /// has it anyway, or else is a hole.
    fn leave(&mut self, id: usize) {
        self.flowing.retain(|other| *other != id);
        if let Some(lane) = self.lanes.remove(&id) {
            self.holes.add(lane.next, lane.end);
        }
        let mut left = Vec::new();
        for (mut start, end) in std::mem::take(&mut self.holes.0) {
            if let Some(lane) = self.lanes.values_mut().find(|l| l.end == start && l.reach > start && !l.retired) {
                lane.end = end.min(lane.reach);
                start = lane.end;
            }
            if start < end {
                left.push((start, end));
            }
        }
        self.holes.0 = left;
    }

    /// Let all but `most` lanes stop after what they just write
    fn retire(&mut self, most: usize) {
        for lane in self.lanes.values_mut().filter(|l| !l.retired).skip(most.max(1)) {
            lane.retired = true;
        }
    }
}

/// How a connection ended
enum End {
    /// It has nothing left to do
    Done,
    Stopped,
    Disk(io::Error),
    Broke(reqwest::Error),
    Status(StatusCode, Option<Duration>),
    /// What was sent is no part of this file
    Unfit,
}

/// A file to download
pub struct Transfer<'a> {
    /// The link, as it is before any redirect
    pub link: Url,
    pub part: &'a Path,
    pub limit: &'a SpeedLimit,
    /// How many connections there are to be, which may change
    pub wanted: &'a (dyn Fn() -> usize + Sync),
    pub tuning: Tuning,
    /// With what is there already
    pub sidecar: Sidecar,
}

/// A [`Transfer`] that runs
struct Running<'a> {
    client: Client,
    link: Url,
    /// Where the link leads to
    direct: Url,
    /// `direct` was refused, as if it had expired
    expired: AtomicBool,
    /// The server was seen to send parts
    proven: AtomicBool,
    file: Arc<File>,
    limit: &'a SpeedLimit,
    board: Mutex<Board>,
    total: u64,
    validators: Validators,
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

impl Running<'_> {
    fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Request a part. Also returns where the answer ends.
    async fn ask(&self, part: &Range<u64>) -> Result<(Response, u64), End> {
        let url = if self.expired.load(Ordering::Relaxed) { &self.link } else { &self.direct };
        let request = self.client.get(url.clone()).header(REFERER, SITE_REFERER);
        let request = request.header(RANGE, format!("bytes={}-{}", part.start, part.end - 1));
        let response = request.send().await.map_err(End::Broke)?;
        let status = response.status();
        if status == StatusCode::PARTIAL_CONTENT {
            return match content_range(&response) {
                Some((start, last, Some(total)))
                    if start == part.start
                        && total == self.total
                        && last < total
                        && self.validators.agree(&Validators::of(response.headers())) =>
                {
                    Ok((response, last + 1))
                }
                _ => Err(End::Unfit),
            };
        }
        if status.is_success() {
            return Err(End::Unfit);
        }
        let after = response.headers().get(RETRY_AFTER).and_then(|v| v.to_str().ok()?.trim().parse().ok());
        Err(End::Status(status, after.map(Duration::from_secs)))
    }

    /// Fetch `part`, from the answer that is there already, if any. A `probe` has no lane yet: it
    /// gets one once the server sends what it asked for.
    async fn fetch(
        &self,
        id: usize,
        part: Range<u64>,
        first: Option<Response>,
        probe: bool,
        mut stop: watch::Receiver<bool>,
    ) -> End {
        let response = match first {
            Some(response) => response,
            None => {
                let asked = tokio::select! {
                    biased;
                    () = stopped(&mut stop) => return End::Stopped,
                    asked = self.ask(&part) => asked,
                };
                let (response, reach) = match asked {
                    Ok(asked) => asked,
                    Err(end) => return end,
                };
                let mut board = self.board();
                self.proven.store(true, Ordering::Relaxed);
                if probe && !board.split(id, part.start) {
                    return End::Done;
                }
                if let Some(lane) = board.lanes.get_mut(&id) {
                    lane.reach = reach;
                }
                response
            }
        };
        let mut stream = response.bytes_stream();
        let mut came = false;
        loop {
            // Only waits are cut short, so that nothing is written once all have ended
            let chunk = tokio::select! {
                biased;
                () = stopped(&mut stop) => return End::Stopped,
                chunk = stream.next() => chunk,
            };
            let chunk = match chunk {
                Some(Ok(chunk)) => chunk,
                Some(Err(e)) => return End::Broke(e),
                // A server may send less than it was asked for
                None => return if came { End::Done } else { End::Unfit },
            };
            if chunk.is_empty() {
                continue;
            }
            came = true;
            let (offset, length) = self.board().claim(id, chunk.len());
            let wait = self.limit.take(chunk.len(), Instant::now());
            #[cfg(test)]
            if let Err(e) = crate::download::tests::disk_takes(offset + length as u64) {
                return End::Disk(e);
            }
            let (file, bytes) = (self.file.clone(), chunk.slice(..length));
            let written = spawn_blocking(move || write_at(&file, &bytes, offset)).await;
            if let Err(e) = written.unwrap_or_else(|e| Err(io::Error::other(e))) {
                return End::Disk(e);
            }
            if self.board().wrote(id, offset, length) {
                return End::Done;
            }
            if !wait.is_zero() {
                tokio::select! {
                    biased;
                    () = stopped(&mut stop) => return End::Stopped,
                    () = tokio::time::sleep(wait) => {}
                }
            }
        }
    }
}

/// How a transfer ended, unless all is there
enum Halt {
    Cancelled,
    Disk(io::Error),
    Failed(anyhow::Error),
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    spawn_blocking(work).await.unwrap_or_else(|e| Err(io::Error::other(e)))
}

/// Open `part` to be written anywhere. If nothing of it is there, it is emptied, but only once the
/// sidecar says so.
fn open(part: &Path, sidecar: &Sidecar) -> io::Result<File> {
    let fresh = sidecar.there() == 0;
    if fresh {
        sidecar.save(part)?;
        // Or else a crash could leave the holes without the sidecar
        #[cfg(unix)]
        if let Some(dir) = part.parent() {
            let _ = File::open(dir).and_then(|dir| dir.sync_all());
        }
    }
    File::options().write(true).create(fresh).truncate(fresh).open(part)
}

impl Transfer<'_> {
    /// Download what is missing, and return the size, or None if cancelled. `first` is an answer with
    /// the file from `at` on, which is missing. Unless all is there in the end, the sidecar tells what is.
    pub async fn run(
        self,
        first: Response,
        at: u64,
        cancel: &mut oneshot::Receiver<()>,
        report: &(impl Fn(DownloadEvent) + Sync),
    ) -> Result<Option<u64>> {
        let Self { link, part, limit, wanted, tuning, mut sidecar } = self;
        let total = sidecar.total;
        // With HTTP/2, all parts would share one connection, and its speed. To set it up reads the certificates.
        let client = blocking(|| crate::download::client_builder().http1_only().build().map_err(io::Error::other));
        let client = client.await.context("Failed to set up the connections")?;
        let file = {
            let (part, sidecar) = (part.to_path_buf(), sidecar.clone());
            blocking(move || open(&part, &sidecar)).await.context("Failed to open temp file")?
        };
        let partial = content_range(&first).filter(|_| first.status() == StatusCode::PARTIAL_CONTENT);
        let mut board = Board { holes: sidecar.done.holes(total), done: sidecar.done.clone(), ..Board::default() };
        let hole = board.holes.0.iter().position(|hole| hole.0 == at).context("Nothing is missing there")?;
        let (start, end) = board.holes.0.remove(hole);
        board.open(0, start..end);
        if let Some(lane) = board.lanes.get_mut(&0) {
            lane.reach = partial.map_or(total, |(_, last, _)| (last + 1).min(total));
        }
        let running = Running {
            client,
            link,
            direct: first.url().clone(),
            expired: AtomicBool::new(false),
            proven: AtomicBool::new(partial.is_some()),
            file: Arc::new(file),
            limit,
            board: Mutex::new(board),
            total,
            validators: sidecar.validators.clone(),
        };
        let halt = running.drive(first, start..end, &mut sidecar, part, wanted, tuning, cancel, report).await;
        let file = running.file;
        match halt {
            None => {}
            Some(Halt::Cancelled) => return Ok(None),
            Some(Halt::Failed(e)) => return Err(e),
            Some(Halt::Disk(e)) => {
                drop(file);
                if sidecar.there() == 0 {
                    // First the file, as its holes need the sidecar
                    let _ = std::fs::remove_file(part);
                    Sidecar::remove(part);
                }
                return Err(e).context("Failed to write chunk to file");
            }
        }
        let path = part.to_path_buf();
        let head = blocking(move || {
            config::sync(&file)?;
            let length = file.metadata()?.len();
            drop(file);
            if length != total {
                return Err(io::Error::other(format!("{length} bytes are there instead of {total}")));
            }
            let mut head = Vec::new();
            File::open(&path)?.take(SNIFF_LEN as u64).read_to_end(&mut head)?;
            // Without holes, it needs none; and it would say that what is done to the file now is a part of it
            Sidecar::remove(&path);
            Ok(head)
        });
        if looks_like_html(&head.await.context("Failed to finalize download")?) {
            anyhow::bail!("web page instead of a comic");
        }
        report(DownloadEvent::Progress { downloaded: total, total });
        Ok(Some(total))
    }
}

impl Running<'_> {
    /// Keep as many connections busy as there may be, until all is there. In the end none runs any
    /// more, and `sidecar` is what is on disk.
    #[allow(clippy::too_many_arguments)]
    async fn drive(
        &self,
        first: Response,
        lane: Range<u64>,
        sidecar: &mut Sidecar,
        part: &Path,
        wanted: &(dyn Fn() -> usize + Sync),
        tuning: Tuning,
        cancel: &mut oneshot::Receiver<()>,
        report: &(impl Fn(DownloadEvent) + Sync),
    ) -> Option<Halt> {
        let (stop, stopping) = watch::channel(false);
        let mut workers = FuturesUnordered::new();
        let spawn = |id: usize, part: Range<u64>, first: Option<Response>, probe: bool| {
            let stopping = stopping.clone();
            async move { (id, probe, self.fetch(id, part, first, probe, stopping).await) }
        };
        let mut ids = 1..;
        let mut next_id = || ids.next().unwrap_or_default();
        // Whether the server sends parts is only known once it does. Until then the first answer is
        // not split, so that one which ignores what it was asked for costs nothing.
        let half = lane.start + (lane.end - lane.start) / 2;
        workers.push(spawn(0, lane.clone(), Some(first), false));
        let mut probing = !self.proven.load(Ordering::Relaxed) && half > lane.start;
        if probing {
            workers.push(spawn(next_id(), half..lane.end, None, true));
        }

        // The most that the server lets through, and the most after connections broke
        let (mut cap, mut allowed) = (MAX_SEGMENTS, MAX_SEGMENTS);
        let (mut strikes, mut grace) = (0, GRACE);
        let mut there_at_strike = 0;
        let mut trouble = Instant::now();
        let mut hold = Instant::now();
        let mut saving: Option<JoinHandle<io::Result<Sidecar>>> = None;
        let mut saved = Instant::now();
        let mut reported = (0, Instant::now());
        let mut tick =
            tokio::time::interval(PROGRESS_INTERVAL.min(SAVE_INTERVAL).min(tuning.backoff.max(Duration::from_millis(1))));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let save = |sidecar: Sidecar| {
            let (file, part) = (self.file.clone(), part.to_path_buf());
            spawn_blocking(move || {
                // It must not tell of what a crash could take away
                config::sync(&file)?;
                drop(file);
                sidecar.save(&part)?;
                Ok(sidecar)
            })
        };
        let snapshot = |last: &Sidecar| Sidecar { done: self.board().done.clone(), ..last.clone() };

        let mut halt = loop {
            if self.board().done.len() == self.total {
                break None;
            }
            probing &= !self.proven.load(Ordering::Relaxed);
            if !probing && Instant::now() >= hold {
                let most = wanted().min(cap).min(allowed).max(1);
                while workers.len() < most {
                    let id = next_id();
                    let Some(part) = self.board().take(id, tuning.min_split) else { break };
                    workers.push(spawn(id, part, None, false));
                }
            }
            tokio::select! {
                biased;
                _ = &mut *cancel => break Some(Halt::Cancelled),
                Some((id, probe, end)) = workers.next(), if !workers.is_empty() => {
                    self.board().leave(id);
                    match end {
                        End::Done | End::Stopped => continue,
                        End::Disk(e) => break Some(Halt::Disk(e)),
                        _ if probe && !self.proven.load(Ordering::Relaxed) => {
                            probing = false;
                            cap = 1;
                            continue;
                        }
                        _ => {}
                    }
                    let there = self.board().done.len();
                    if there > there_at_strike {
                        (strikes, there_at_strike) = (0, there);
                    }
                    trouble = Instant::now();
                    if let End::Status(status, _) = &end
                        && matches!(status.as_u16(), 401 | 403 | 404 | 410)
                        && self.direct != self.link
                        && !self.expired.swap(true, Ordering::Relaxed)
                    {
                        continue;
                    }
                    let others = workers.len();
                    if others > 0 {
                        match &end {
                            End::Broke(_) => allowed = others,
                            _ if others < self.board().peak && grace > 0 => grace -= 1,
                            _ => cap = cap.min(others),
                        }
                    } else {
                        strikes += 1;
                        allowed = 1;
                        let hopeless = match &end {
                            End::Broke(_) => false,
                            End::Status(status, _) => !status.is_server_error() && !matches!(status.as_u16(), 403 | 408 | 429),
                            _ => true,
                        };
                        if hopeless || strikes > MAX_STRIKES {
                            break Some(Halt::Failed(match end {
                                End::Broke(e) => anyhow::Error::new(e).context("Error while downloading chunk"),
                                End::Status(status, _) => Refused(format!("HTTP {}", status.as_u16())).into(),
                                _ => Refused("the rest of the file is not sent, or has changed".into()).into(),
                            }));
                        }
                    }
                    let asked = if let End::Status(_, Some(after)) = end { after.min(MAX_WAIT) } else { Duration::ZERO };
                    hold = Instant::now() + asked.max(tuning.backoff * 2u32.pow(strikes));
                }
                done = async { saving.as_mut().expect("only polled if there is one").await }, if saving.is_some() => {
                    saving = None;
                    match done.unwrap_or_else(|e| Err(io::Error::other(e))) {
                        Ok(done) => *sidecar = done,
                        Err(e) => break Some(Halt::Disk(e)),
                    }
                }
                _ = tick.tick() => {
                    let there = self.board().done.len();
                    let due = if there == reported.0 { IDLE_INTERVAL } else { PROGRESS_INTERVAL };
                    if reported.1.elapsed() >= due {
                        reported = (there, Instant::now());
                        report(DownloadEvent::Progress { downloaded: there, total: self.total });
                    }
                    if saving.is_none() && saved.elapsed() >= SAVE_INTERVAL && there > sidecar.there() {
                        saved = Instant::now();
                        saving = Some(save(snapshot(sidecar)));
                    }
                    if allowed < MAX_SEGMENTS && trouble.elapsed() >= REGROW {
                        (allowed, trouble) = (allowed + 1, Instant::now());
                    }
                    self.board().retire(wanted());
                }
            }
        };

        // Nobody may still write once the file is another's, or gone
        let _ = stop.send(true);
        while let Some((_, _, end)) = workers.next().await {
            if let End::Disk(e) = end {
                halt = Some(Halt::Disk(e));
            }
        }
        if let Some(saving) = saving.take() {
            match saving.await.unwrap_or_else(|e| Err(io::Error::other(e))) {
                Ok(done) => *sidecar = done,
                Err(e) => halt = Some(Halt::Disk(e)),
            }
        }
        if let Some(Halt::Cancelled | Halt::Failed(_)) = halt {
            match save(snapshot(sidecar)).await.unwrap_or_else(|e| Err(io::Error::other(e))) {
                Ok(done) => *sidecar = done,
                Err(e) => halt = Some(Halt::Disk(e)),
            }
        }
        halt
    }
}

#[cfg(test)]
mod tests;
