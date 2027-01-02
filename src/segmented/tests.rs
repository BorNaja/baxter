use super::*;
use crate::archive::tests::files_in;
use crate::download::tests::{DISK, into_dir, temp_dir};
use crate::download::{self, DownloadOptions, Outcome, Resume, download_comic, http_client};
use crate::history::{Entry, State};
use std::sync::atomic::AtomicUsize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MIB: usize = 1 << 20;
const PIECE: usize = 16 << 10;

fn sha256(bytes: &[u8]) -> Vec<u8> {
    ring::digest::digest(&ring::digest::SHA256, bytes).as_ref().to_vec()
}

/// Bytes that do not repeat, so that a part at a wrong place shows
fn noise(length: usize, mut seed: u64) -> Vec<u8> {
    let mut bytes = b"PK".to_vec();
    while bytes.len() < length {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        bytes.extend((seed >> 24).to_le_bytes());
    }
    bytes.truncate(length);
    bytes
}

/// How a server sends a file
#[derive(Clone)]
struct Site {
    body: Vec<u8>,
    /// More header lines of each answer
    headers: String,
    /// Sends parts
    ranges: bool,
    /// Says how long the file is
    length: bool,
    /// Refuses more connections at once with this status
    most: usize,
    refusal: &'static str,
    /// The wait after each piece
    pace: Duration,
    /// The same for the nth connection
    slow: Option<(usize, Duration)>,
    /// Once this much was sent, it breaks off all there are and refuses the rest
    dies_after: usize,
    /// The nth connection breaks off after as many bytes
    breaks: Option<(usize, usize)>,
    /// Sends no more than this for one request
    longest: usize,
}

impl Site {
    fn new(body: Vec<u8>) -> Self {
        Self {
            body,
            headers: String::new(),
            ranges: true,
            length: true,
            most: usize::MAX,
            refusal: "429 Too Many Requests",
            pace: Duration::from_millis(1),
            slow: None,
            dies_after: usize::MAX,
            breaks: None,
            longest: usize::MAX,
        }
    }
}

/// A range: the first byte, and the one after the last, if it says where to end
type Asked = Option<(usize, Option<usize>)>;

/// What a server saw
#[derive(Default)]
struct Seen {
    /// What each request to the file asked for
    asked: Mutex<Vec<Asked>>,
    /// How much each connection was sent
    sent: Mutex<Vec<usize>>,
    open: AtomicUsize,
    peak: AtomicUsize,
    refused: AtomicUsize,
}

impl Seen {
    fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }

    fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }
}

async fn answer(mut socket: TcpStream, site: &Site, seen: &Seen, request: &str) -> io::Result<()> {
    let asked = request.lines().find_map(|line| line.strip_prefix("range: bytes=")).map(|range| {
        let (start, last) = range.trim().split_once('-').unwrap();
        (start.parse().unwrap(), last.parse().ok().map(|last: usize| last + 1))
    });
    let n = {
        let mut all = seen.asked.lock().unwrap();
        all.push(asked);
        seen.sent.lock().unwrap().push(0);
        all.len() - 1
    };
    let total = site.body.len();
    let dead = || seen.sent.lock().unwrap().iter().sum::<usize>() >= site.dies_after;
    let open = seen.open.load(Ordering::SeqCst);
    if open >= site.most || dead() {
        seen.refused.fetch_add(1, Ordering::SeqCst);
        let text = format!("HTTP/1.1 {}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n", site.refusal);
        return socket.write_all(text.as_bytes()).await;
    }
    seen.peak.fetch_max(seen.open.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
    let sent = async {
        let mut head = format!("Connection: close\r\n{}", site.headers);
        let (start, end) = match asked.filter(|_| site.ranges) {
            Some((start, _)) if start >= total => {
                let text = format!("HTTP/1.1 416 No\r\n{head}Content-Range: bytes */{total}\r\nContent-Length: 0\r\n\r\n");
                return socket.write_all(text.as_bytes()).await;
            }
            Some((start, end)) => {
                let end = end.unwrap_or(total).min(start.saturating_add(site.longest));
                head = format!("HTTP/1.1 206 Partial Content\r\n{head}Content-Range: bytes {start}-{}/{total}\r\n", end - 1);
                (start, end)
            }
            None => {
                head = format!("HTTP/1.1 200 OK\r\n{head}");
                (0, total)
            }
        };
        if site.length {
            head += &format!("Content-Length: {}\r\n", end - start);
        }
        socket.write_all(format!("{head}Content-Disposition: attachment; filename=\"x.cbz\"\r\n\r\n").as_bytes()).await?;
        for piece in site.body[start..end].chunks(PIECE) {
            if dead() || site.breaks.is_some_and(|(nth, most)| nth == n && seen.sent.lock().unwrap()[n] >= most) {
                break;
            }
            socket.write_all(piece).await?;
            seen.sent.lock().unwrap()[n] += piece.len();
            tokio::time::sleep(site.slow.filter(|(nth, _)| *nth == n).map_or(site.pace, |(_, pace)| pace)).await;
        }
        Ok(())
    }
    .await;
    seen.open.fetch_sub(1, Ordering::SeqCst);
    sent
}

/// Serves a page whose mirrors are these. The sites may be changed while it runs.
async fn serve(sites: Vec<Site>) -> (String, Arc<Mutex<Vec<Site>>>, Vec<Arc<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Vec<Arc<Seen>> = sites.iter().map(|_| Arc::default()).collect();
    let links = (0..sites.len()).map(|n| format!("<a class='aio-red' href='{base}/{n}'>Mirror {n}</a>"));
    let page = format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{}", links.collect::<String>());
    let sites = Arc::new(Mutex::new(sites));
    tokio::spawn({
        let (sites, seen) = (sites.clone(), seen.clone());
        async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (sites, seen, page) = (sites.clone(), seen.clone(), page.clone());
                tokio::spawn(async move {
                    let mut request = [0; 2048];
                    let n = socket.read(&mut request).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&request[..n]).into_owned();
                    let path = request.split(' ').nth(1).unwrap_or_default().trim_start_matches('/').to_string();
                    // The client may be gone at any time
                    let _ = match path.parse::<usize>() {
                        Ok(at) => {
                            let site = sites.lock().unwrap()[at].clone();
                            answer(socket, &site, &seen[at], &request).await
                        }
                        Err(_) => socket.write_all(page.as_bytes()).await,
                    };
                });
            }
        }
    });
    (base, sites, seen)
}

/// Into `dir`, over `segments` connections, and also if the file is small
fn options(dir: &Path, segments: usize) -> DownloadOptions {
    let mut options = into_dir(dir);
    options.config.download_segments = segments;
    options.tuning = Tuning { min_size: 64 << 10, min_split: 64 << 10, backoff: Duration::from_millis(20) };
    options
}

/// Download, and cancel once `enough` is there. Returns what was reported too.
async fn run(url: &str, options: &DownloadOptions, enough: u64) -> (Result<Outcome>, Vec<(u64, u64)>, Option<Resume>) {
    let (cancel, cancelled) = oneshot::channel();
    let (cancel, reports, resume) = (Mutex::new(Some(cancel)), Mutex::new(Vec::new()), Mutex::new(None));
    let report = |event| {
        let (downloaded, total) = match event {
            DownloadEvent::Progress { downloaded, total } => (downloaded, total),
            DownloadEvent::Started { resume: from, offset } => {
                let total = from.total;
                *resume.lock().unwrap() = Some(from);
                (offset, total)
            }
            _ => return,
        };
        reports.lock().unwrap().push((downloaded, total));
        if downloaded >= enough {
            cancel.lock().unwrap().take();
        }
    };
    let client = http_client().unwrap();
    let download = download_comic(&client, url, "T", options, cancelled, &report);
    let outcome = tokio::time::timeout(Duration::from_secs(30), download).await.expect("it hangs");
    (outcome, reports.into_inner().unwrap(), resume.into_inner().unwrap())
}

/// The comic is the only file in `dir`, and is `body`
fn assert_saved(outcome: &Result<Outcome>, dir: &Path, body: &[u8]) {
    let Ok(Outcome::Saved(saved)) = outcome else { panic!("{outcome:?}") };
    assert_eq!(saved.size, body.len() as u64);
    let files = files_in(dir);
    assert_eq!(files.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["x/x.cbz"]);
    assert_eq!(sha256(&files[0].1), sha256(body));
}

/// Never back, nor beyond the end
fn assert_steady(reports: &[(u64, u64)], total: usize) {
    assert!(reports.is_sorted_by_key(|r| r.0), "{reports:?}");
    assert!(reports.iter().all(|r| r.0 <= total as u64 && r.1 == total as u64), "{reports:?}");
    assert_eq!(reports.last().unwrap().0, total as u64);
}

#[tokio::test]
async fn four_connections_make_one_file() {
    let (dir, body) = (temp_dir(), noise(6 * MIB, 1));
    let (url, _, seen) = serve(vec![Site::new(body.clone())]).await;
    let mut options = options(&dir, 4);
    // Large enough that none is split again: a server may still count a connection that was just closed
    options.tuning.min_split = 2 * MIB as u64;
    let (outcome, reports, _) = run(&url, &options, u64::MAX).await;
    assert_saved(&outcome, &dir, &body);
    assert_steady(&reports, body.len());
    assert_eq!((seen[0].peak(), seen[0].asked().len()), (4, 4));
    // The first is a plain request, whose answer is used
    assert_eq!(seen[0].asked()[0], None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn one_connection_or_a_small_file_is_a_single_stream() {
    let body = noise(MIB, 2);
    for (segments, min_size) in [(1, 0), (4, 2 * MIB as u64)] {
        let dir = temp_dir();
        let (url, _, seen) = serve(vec![Site::new(body.clone())]).await;
        let mut options = options(&dir, segments);
        options.tuning.min_size = min_size;
        assert_saved(&run(&url, &options, u64::MAX).await.0, &dir, &body);
        assert_eq!(seen[0].asked(), [None]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test]
async fn a_server_without_parts_or_a_length_sends_a_single_stream() {
    let body = noise(2 * MIB, 3);
    let plain = Site { ranges: false, ..Site::new(body.clone()) };
    // What the server is like, and the most requests it may get
    for (site, most) in [
        (plain.clone(), 2),
        (Site { headers: "Accept-Ranges: bytes\r\n".into(), ..plain.clone() }, 2),
        (Site { headers: "Accept-Ranges: none\r\n".into(), ..plain.clone() }, 1),
        (Site { length: false, ..plain.clone() }, 1),
        (Site { length: false, ..Site::new(body.clone()) }, 1),
    ] {
        let dir = temp_dir();
        let (url, _, seen) = serve(vec![site]).await;
        assert_saved(&run(&url, &options(&dir, 4), u64::MAX).await.0, &dir, &body);
        let asked = seen[0].asked();
        assert!(asked.len() <= most && asked[0].is_none(), "{asked:?}");
        // All of it came with the first answer
        assert_eq!(seen[0].sent.lock().unwrap()[0], body.len());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test]
async fn a_busy_server_gets_fewer_connections() {
    let body = noise(4 * MIB, 4);
    for refusal in ["429 Too Many Requests", "503 Service Unavailable", "403 Forbidden"] {
        for most in [1, 2] {
            let dir = temp_dir();
            let (url, _, seen) = serve(vec![Site { most, refusal, ..Site::new(body.clone()) }]).await;
            let (outcome, reports, _) = run(&url, &options(&dir, 4), u64::MAX).await;
            assert_saved(&outcome, &dir, &body);
            assert_steady(&reports, body.len());
            let refused = seen[0].refused.load(Ordering::SeqCst);
            assert_eq!(seen[0].peak(), most, "{refusal}");
            assert!((1..=8).contains(&refused), "{refusal}: {refused}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[tokio::test]
async fn a_connection_that_breaks_off_costs_nothing_that_came() {
    let body = noise(4 * MIB, 5);
    // The first one, which had the whole file, and one of the others
    for nth in [0, 2] {
        let dir = temp_dir();
        let (url, _, seen) = serve(vec![Site { breaks: Some((nth, 5 * PIECE)), ..Site::new(body.clone()) }]).await;
        let (outcome, reports, _) = run(&url, &options(&dir, 4), u64::MAX).await;
        assert_saved(&outcome, &dir, &body);
        assert_steady(&reports, body.len());
        // Not all anew. What is under way when a part is given to another is lost.
        assert!(seen[0].sent.lock().unwrap().iter().sum::<usize>() < body.len() * 3 / 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test]
async fn short_answers_are_asked_for_the_rest() {
    let (dir, body) = (temp_dir(), noise(2 * MIB, 6));
    let (url, _, _) = serve(vec![Site { longest: 100_000, ..Site::new(body.clone()) }]).await;
    assert_saved(&run(&url, &options(&dir, 4), u64::MAX).await.0, &dir, &body);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Pause after about a quarter, and check what is left. Returns the options to go on with.
async fn paused(url: &str, sites: &Mutex<Vec<Site>>, dir: &Path) -> (DownloadOptions, Sidecar) {
    // Progress is not reported all the time, and this must not be over before it is
    let pace = std::mem::replace(&mut sites.lock().unwrap()[0].pace, Duration::from_millis(12));
    let total = sites.lock().unwrap()[0].body.len();
    let options = options(dir, 4);
    options.keep_partial.store(true, Ordering::Relaxed);
    let (outcome, _, resume) = run(url, &options, total as u64 / 4).await;
    sites.lock().unwrap()[0].pace = pace;
    assert!(matches!(outcome, Ok(Outcome::Cancelled)), "{outcome:?}");
    let resume = resume.unwrap();
    let sidecar = Sidecar::load(&resume.part).unwrap().unwrap();
    // With holes, so that its length says nothing
    assert!(sidecar.done.0.len() > 1, "{sidecar:?}");
    assert_eq!(resume.there(), Some(sidecar.there()));
    assert!(sidecar.there() < resume.part.metadata().unwrap().len());
    (DownloadOptions { keep_partial: Arc::default(), resume: Some(resume), ..options }, sidecar)
}

/// `body` with other bytes where `sidecar` says it is there: if any is fetched again, it shows
fn poisoned(body: &[u8], sidecar: &Sidecar) -> Vec<u8> {
    let mut body = body.to_vec();
    for (start, end) in &sidecar.done.0 {
        body[*start as usize..*end as usize].fill(b'!');
    }
    body
}

#[tokio::test]
async fn a_paused_download_fetches_only_what_is_missing() {
    // Also if there is to be only one connection by now
    for segments in [4, 1] {
        let (dir, body) = (temp_dir(), noise(4 * MIB, 7));
        let site = Site { headers: "ETag: \"a\"\r\nLast-Modified: Mon\r\n".into(), ..Site::new(body.clone()) };
        let (url, sites, seen) = serve(vec![site]).await;
        let (mut options, sidecar) = paused(&url, &sites, &dir).await;
        let before = seen[0].asked().len();
        sites.lock().unwrap()[0].body = poisoned(&body, &sidecar);
        options.config.download_segments = segments;
        let (outcome, reports, _) = run(&url, &options, u64::MAX).await;
        assert_saved(&outcome, &dir, &body);
        assert_steady(&reports, body.len());
        assert_eq!(reports[0].0, sidecar.there());
        let asked = seen[0].asked().split_off(before);
        let holes = sidecar.done.holes(sidecar.total);
        assert!(asked.len() >= holes.0.len(), "{asked:?}");
        for (start, end) in asked.into_iter().map(Option::unwrap) {
            let (start, end) = (start as u64, end.map(|end| end as u64));
            // Only the first does not say where to end
            assert!(holes.0.iter().any(|h| h.0 <= start && end.unwrap_or(h.1) <= h.1 && start < h.1), "{start} {end:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test]
async fn a_file_that_changed_is_started_over() {
    let (old, new) = (noise(4 * MIB, 8), noise(4 * MIB, 9));
    let lines = |etag: &str, date: &str| {
        let line = |name: &str, value: &str| if value.is_empty() { String::new() } else { format!("{name}: {value}\r\n") };
        line("ETag", etag) + &line("Last-Modified", date)
    };
    for (before, after) in [(("\"a\"", ""), ("\"b\"", "")), (("", "Mon"), ("", "Tue")), (("\"a\"", "Mon"), ("\"b\"", "Mon"))] {
        let dir = temp_dir();
        let (url, sites, _) = serve(vec![Site { headers: lines(before.0, before.1), ..Site::new(old.clone()) }]).await;
        let (options, _) = paused(&url, &sites, &dir).await;
        sites.lock().unwrap()[0] = Site { headers: lines(after.0, after.1), ..Site::new(new.clone()) };
        let (outcome, reports, _) = run(&url, &options, u64::MAX).await;
        assert_saved(&outcome, &dir, &new);
        assert_eq!(reports[0].0, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
    // Of another size, or from a server that by now sends only all of it
    let longer = noise(5 * MIB, 10);
    for site in [Site::new(longer.clone()), Site { ranges: false, ..Site::new(longer.clone()) }] {
        let dir = temp_dir();
        let (url, sites, _) = serve(vec![Site::new(old.clone())]).await;
        let (options, _) = paused(&url, &sites, &dir).await;
        sites.lock().unwrap()[0] = site;
        assert_saved(&run(&url, &options, u64::MAX).await.0, &dir, &longer);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test]
async fn parts_of_another_version_are_not_mixed_in() {
    let (dir, body) = (temp_dir(), noise(2 * MIB, 11));
    let (url, sites, seen) = serve(vec![Site { headers: "ETag: \"a\"\r\n".into(), ..Site::new(body.clone()) }]).await;
    // As if the other connections came to another server behind the same name
    let change = async {
        while seen[0].asked().is_empty() {
            tokio::task::yield_now().await;
        }
        sites.lock().unwrap()[0] = Site { headers: "ETag: \"b\"\r\n".into(), ..Site::new(noise(2 * MIB, 99)) };
    };
    let options = options(&dir, 4);
    let ((outcome, ..), ()) = tokio::join!(run(&url, &options, u64::MAX), change);
    assert_saved(&outcome, &dir, &body);
    assert!(seen[0].asked().len() > 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn work_is_taken_from_a_slow_connection() {
    let (dir, body) = (temp_dir(), noise(4 * MIB, 12));
    // At this pace, a quarter of the file would take it 6 seconds
    let slow = Some((1, Duration::from_millis(100)));
    let (url, _, seen) = serve(vec![Site { slow, ..Site::new(body.clone()) }]).await;
    let start = Instant::now();
    let (outcome, reports, _) = run(&url, &options(&dir, 4), u64::MAX).await;
    assert_saved(&outcome, &dir, &body);
    assert_steady(&reports, body.len());
    assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
    let sent = seen[0].sent.lock().unwrap().clone();
    assert!(sent.len() > 4 && sent[1] < body.len() / 8, "{sent:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn all_connections_share_the_speed_limit() {
    let (dir, body) = (temp_dir(), noise(3 * MIB, 13));
    let (url, _, seen) = serve(vec![Site { pace: Duration::ZERO, ..Site::new(body.clone()) }]).await;
    let mut options = options(&dir, 4);
    options.tuning.min_split = MIB as u64;
    let rate = 2 * MIB as u64;
    options.limit.set(rate);
    let (cancel, cancelled) = oneshot::channel();
    let start = Instant::now();
    let fastest = Mutex::new(0f64);
    let report = |event| {
        if let DownloadEvent::Progress { downloaded, .. } = event {
            // Each may be ahead by what it got at once
            let over = downloaded as f64 - start.elapsed().as_secs_f64() * rate as f64;
            let mut fastest = fastest.lock().unwrap();
            *fastest = fastest.max(over);
        }
    };
    let client = http_client().unwrap();
    let outcome = download_comic(&client, &url, "T", &options, cancelled, &report).await;
    drop(cancel);
    assert_saved(&outcome, &dir, &body);
    assert!(start.elapsed() >= Duration::from_millis(1300), "{:?}", start.elapsed());
    assert!(*fastest.lock().unwrap() < MIB as f64, "{fastest:?}");
    assert_eq!(seen[0].peak(), 4);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_partial_file_without_a_sidecar_goes_on_from_its_end() {
    let (dir, body) = (temp_dir(), noise(2 * MIB, 14));
    let (url, _, seen) = serve(vec![Site::new(body.clone())]).await;
    let part = dir.join("x.part");
    std::fs::write(&part, &body[..700_000]).unwrap();
    let mut options = options(&dir, 4);
    options.resume = Some(Resume { part, url: format!("{url}/0"), total: body.len() as u64 });
    let (outcome, reports, _) = run(&url, &options, u64::MAX).await;
    assert_saved(&outcome, &dir, &body);
    assert_eq!(reports[0].0, 700_000);
    assert_eq!(seen[0].asked(), [Some((700_000, None))]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_cancelled_download_leaves_neither_file() {
    let (dir, body) = (temp_dir(), noise(4 * MIB, 15));
    let (url, sites, seen) = serve(vec![Site { pace: Duration::from_millis(12), ..Site::new(body.clone()) }]).await;
    let (outcome, _, _) = run(&url, &options(&dir, 4), MIB as u64).await;
    assert!(matches!(outcome, Ok(Outcome::Cancelled)), "{outcome:?}");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    // All connections are closed at once
    tokio::time::timeout(Duration::from_secs(2), async {
        while seen[0].open.load(Ordering::SeqCst) > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a connection is still open");

    // One that is cancelled while it is paused, or is loose, as of an earlier version
    for loose in [false, true] {
        let (mut options, _) = paused(&url, &sites, &dir).await;
        let mut resume = options.resume.take().unwrap();
        if loose {
            let to = dir.join("x.part");
            std::fs::rename(Sidecar::path(&resume.part), Sidecar::path(&to)).unwrap();
            std::fs::rename(&resume.part, &to).unwrap();
            // Windows has a lock file in there
            std::fs::remove_dir_all(resume.part.parent().unwrap()).unwrap();
            resume.part = to;
        }
        resume.discard(&options.config);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "{loose}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn the_next_mirror_fills_the_holes() {
    let (dir, body) = (temp_dir(), noise(4 * MIB, 16));
    // Where the first mirror gives up is not known before, so the second one is checked by what it is asked for
    let dying = Site { dies_after: 2 * MIB, refusal: "503 Busy", headers: "ETag: \"a\"\r\n".into(), ..Site::new(body.clone()) };
    let other = Site { headers: "ETag: \"b\"\r\n".into(), ..Site::new(body.clone()) };
    let (url, _, seen) = serve(vec![dying, other]).await;
    let (outcome, reports, resume) = run(&url, &options(&dir, 4), u64::MAX).await;
    assert_saved(&outcome, &dir, &body);
    assert_steady(&reports, body.len());
    assert!(resume.unwrap().url.ends_with("/1"));
    assert!(seen[1].asked().iter().all(Option::is_some));
    assert!(seen[1].sent.lock().unwrap().iter().sum::<usize>() < body.len() * 7 / 8);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn after_every_mirror_failed_a_later_try_goes_on() {
    let (dir, body) = (temp_dir(), noise(4 * MIB, 17));
    let (url, sites, _) = serve(vec![Site { dies_after: 2 * MIB, ..Site::new(body.clone()) }]).await;
    let mut options = options(&dir, 4);
    options.resumable = true;
    let (outcome, _, resume) = run(&url, &options, u64::MAX).await;
    assert!(outcome.unwrap_err().to_string().contains("HTTP 429"));
    let resume = resume.unwrap();
    let sidecar = Sidecar::load(&resume.part).unwrap().unwrap();
    assert!(sidecar.there() > MIB as u64);
    sites.lock().unwrap()[0] = Site::new(poisoned(&body, &sidecar));
    options.resume = Some(resume);
    assert_saved(&run(&url, &options, u64::MAX).await.0, &dir, &body);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_full_disk_leaves_what_is_known_to_be_there() {
    let (dir, body) = (temp_dir(), noise(4 * MIB, 18));
    let (url, sites, _) = serve(vec![Site::new(body.clone())]).await;
    let mut options = options(&dir, 4);
    options.resumable = true;
    DISK.set(3 * MIB as u64 + 400_000);
    let (outcome, _, resume) = run(&url, &options, u64::MAX).await;
    DISK.set(u64::MAX);
    assert!(outcome.is_err());
    let resume = resume.unwrap();
    let sidecar = Sidecar::load(&resume.part).unwrap().unwrap();
    assert!(sidecar.there() > 0);
    let part = std::fs::read(&resume.part).unwrap();
    for (start, end) in &sidecar.done.0 {
        let place = *start as usize..*end as usize;
        assert!(part[place.clone()] == body[place]);
    }
    sites.lock().unwrap()[0].body = poisoned(&body, &sidecar);
    options.resume = Some(resume);
    assert_saved(&run(&url, &options, u64::MAX).await.0, &dir, &body);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_broken_sidecar_means_to_start_over() {
    let body = noise(2 * MIB, 19);
    for segments in [4, 1] {
        let dir = temp_dir();
        let (url, sites, _) = serve(vec![Site::new(body.clone())]).await;
        let (mut options, _) = paused(&url, &sites, &dir).await;
        let part = options.resume.as_ref().unwrap().part.clone();
        std::fs::write(Sidecar::path(&part), "{\"version\":1").unwrap();
        assert_eq!(options.resume.as_ref().unwrap().there(), Some(0));
        options.config.download_segments = segments;
        let (outcome, reports, _) = run(&url, &options, u64::MAX).await;
        assert_saved(&outcome, &dir, &body);
        assert_eq!(reports[0].0, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test]
async fn a_startup_keeps_the_sidecar_of_a_partial_file() {
    let (dir, body) = (temp_dir(), noise(4 * MIB, 20));
    let (url, sites, _) = serve(vec![Site::new(body.clone())]).await;
    let (mut options, sidecar) = paused(&url, &sites, &dir).await;
    let resume = options.resume.take().unwrap();
    // As if by a process that has ended: its directory is not locked any more
    let work = dir.join("baxter-1-0");
    std::fs::create_dir(&work).unwrap();
    let part = work.join("x.part");
    std::fs::rename(&resume.part, &part).unwrap();
    std::fs::rename(Sidecar::path(&resume.part), Sidecar::path(&part)).unwrap();
    std::fs::write(work.join("junk"), "x").unwrap();
    std::fs::remove_dir_all(resume.part.parent().unwrap()).unwrap();
    let total_bytes = resume.total;
    let entry = Entry {
        state: State::Downloading,
        part: Some(part.clone()),
        download_url: Some(resume.url.clone()),
        total_bytes,
        ..Entry::default()
    };
    download::sweep(&options.config, std::slice::from_ref(&entry));
    assert!(!work.join("junk").exists());
    assert_eq!(Sidecar::load(&part).unwrap().unwrap(), sidecar);
    options.resume = entry.resume();
    let (outcome, reports, _) = run(&url, &options, u64::MAX).await;
    assert_saved(&outcome, &dir, &body);
    assert_eq!(reports[0].0, sidecar.there());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn the_number_of_connections_changes_while_it_runs() {
    for (from, to) in [(4, 1), (2, 6)] {
        let (dir, body) = (temp_dir(), noise(6 * MIB, 21));
        let (url, _, seen) = serve(vec![Site { pace: Duration::from_millis(4), ..Site::new(body.clone()) }]).await;
        let options = options(&dir, 3);
        options.segments.store(from, Ordering::Relaxed);
        let change = async {
            while seen[0].open.load(Ordering::SeqCst) < from {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            options.segments.store(to, Ordering::Relaxed);
            while seen[0].open.load(Ordering::SeqCst) != to {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        let change = tokio::time::timeout(Duration::from_secs(10), change);
        let ((outcome, ..), changed) = tokio::join!(run(&url, &options, u64::MAX), change);
        assert!(changed.is_ok(), "{from} {to}");
        assert_saved(&outcome, &dir, &body);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn ranges_join_and_have_holes() {
    let mut ranges = Ranges::default();
    for (start, end) in [(10, 20), (40, 50), (20, 25), (5, 5), (0, 3), (24, 41)] {
        ranges.add(start, end);
    }
    assert_eq!(ranges.0, [(0, 3), (10, 50)]);
    assert_eq!((ranges.len(), ranges.holes(60).0, ranges.holes(50).0), (43, vec![(3, 10), (50, 60)], vec![(3, 10)]));
    assert_eq!(Ranges::default().holes(9).0, [(0, 9)]);
}

#[test]
fn a_sidecar_is_not_trusted_beyond_the_file() {
    let dir = temp_dir();
    let part = dir.join("a.part");
    assert!(Sidecar::load(&part).is_none());
    let mut sidecar = Sidecar::new("u".into(), 100, Validators::default());
    sidecar.done = Ranges(vec![(60, 90), (0, 20), (10, 30), (80, 400), (7, 2)]);
    sidecar.save(&part).unwrap();
    assert_eq!(Sidecar::load(&part).unwrap().unwrap().there(), 0);
    std::fs::write(&part, [1; 70]).unwrap();
    assert_eq!(Sidecar::load(&part).unwrap().unwrap().done.0, [(0, 30), (60, 70)]);
    std::fs::write(Sidecar::path(&part), r#"{"version":2,"url":"u","total":100,"done":[]}"#).unwrap();
    assert!(Sidecar::load(&part).unwrap().is_err());
    Sidecar::start_over(&part).unwrap();
    assert_eq!(files_in(&dir), [("a.part".to_string(), Vec::new())]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Whatever order things happen in, each byte is written once
#[test]
fn no_byte_is_fetched_twice_or_lost() {
    for seed in 0..300u64 {
        let mut state = seed;
        let mut random = |below: u64| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % below.max(1)
        };
        let total = 5_000;
        let mut written = vec![0u8; total as usize];
        let mut board = Board::default();
        board.open(0, 0..total);
        // Where the stream of each lane is, which must be where it writes
        let mut streams = BTreeMap::from([(0usize, 0u64)]);
        let mut next = 1;
        while board.done.len() < total {
            let ids: Vec<usize> = streams.keys().copied().collect();
            match random(8) {
                0 if streams.len() < 6 => {
                    if let Some(part) = board.take(next, 50) {
                        streams.insert(next, part.start);
                        next += 1;
                    }
                }
                1 if streams.len() < 6 => {
                    let start = random(total);
                    if board.split(next, start) {
                        streams.insert(next, start);
                        next += 1;
                    }
                }
                2 if !ids.is_empty() => {
                    let id = ids[random(ids.len() as u64) as usize];
                    board.leave(id);
                    streams.remove(&id);
                }
                _ if !ids.is_empty() => {
                    let id = ids[random(ids.len() as u64) as usize];
                    let chunk = 1 + random(200);
                    let (offset, length) = board.claim(id, chunk as usize);
                    let stream = streams.get_mut(&id).unwrap();
                    assert!(length == 0 || offset == *stream, "seed {seed}: {offset} instead of {stream}");
                    *stream += chunk;
                    written[offset as usize..][..length].iter_mut().for_each(|n| *n += 1);
                    if board.wrote(id, offset, length) {
                        board.leave(id);
                        streams.remove(&id);
                    }
                }
                _ => {}
            }
            let open: u64 = board.lanes.values().map(|l| l.end - l.next).sum();
            assert_eq!(open + board.holes.len() + board.done.len(), total, "seed {seed}");
        }
        assert!(written.iter().all(|n| *n == 1), "seed {seed}");
    }
}
