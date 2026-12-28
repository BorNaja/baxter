//! Cover images: fetched and decoded in the background, with the fetched bytes on
//! disk for the next run. Keeping decoded ones in memory is up to the caller.

use crate::diskcache::DiskCache;
use anyhow::Result;
use futures_util::StreamExt;
use image::{DynamicImage, ImageReader, Limits};
use reqwest::Client;
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::spawn_blocking;

const MAX_FETCHES: usize = 4;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BYTES: usize = 5 * 1024 * 1024;
/// A small file can still decode to a huge image
const MAX_SIDE: u32 = 10_000;
const MAX_DECODED_BYTES: u64 = 256 * 1024 * 1024;
/// shortcut: the cache may go over its cap by this many covers, as each check reads the whole
/// directory; count the bytes written if that ever matters
const WRITES_PER_EVICTION: usize = 50;
/// Largest size returned, in pixels; more than a card shows
const KEPT_SIZE: (u32, u32) = (600, 900);

/// Clones share the limit on fetches at once
#[derive(Clone)]
pub struct Covers {
    client: Client,
    /// The cache on disk and its size cap in bytes; None fetches every time
    disk: Option<(DiskCache, u64)>,
    fetches: Arc<Semaphore>,
    /// How many covers were written to `disk`
    written: Arc<AtomicUsize>,
}

impl Covers {
    pub fn new(client: Client) -> Self {
        Self { client, disk: None, fetches: Arc::new(Semaphore::new(MAX_FETCHES)), written: Arc::default() }
    }

    /// Keep fetched covers in `disk`, first cutting it to `max` bytes in the background
    pub fn use_disk(&mut self, disk: DiskCache, max: u64) {
        let old = disk.clone();
        self.disk = Some((disk, max));
        std::thread::spawn(move || old.evict(max));
    }

    /// The cache on disk, if there is one
    pub fn disk(&self) -> Option<DiskCache> {
        self.disk.as_ref().map(|(disk, _)| disk.clone())
    }

    /// Change the size cap of the cache on disk, if there is one
    pub fn limit_disk(&mut self, max: u64) {
        if let Some((disk, _)) = self.disk.take() {
            self.use_disk(disk, max);
        }
    }

    /// The cover at `url`, from disk or else the network, scaled down to at most
    /// 600x900. Dropping the future stops the fetch.
    pub async fn load(&self, url: &str) -> Result<DynamicImage> {
        let _permit = self.fetches.acquire().await?;

        if let Some((cache, _)) = self.disk.clone() {
            let url = url.to_string();
            let hit = spawn_blocking(move || {
                let image = decode(&cache.read(&url, None)?);
                // A damaged file is fetched again
                if image.is_err() {
                    cache.remove(&url);
                }
                image.ok()
            })
            .await?;
            if let Some(image) = hit {
                return Ok(image);
            }
        }

        let bytes = fetch(&self.client, url).await?;
        let (disk, written, url) = (self.disk.clone(), self.written.clone(), url.to_string());
        spawn_blocking(move || {
            let image = decode(&bytes)?;
            // Only what decodes is worth keeping, and a cap of 0 keeps nothing
            if let Some((cache, max)) = disk.filter(|(_, max)| *max > 0) {
                cache.write(&url, &bytes);
                if (written.fetch_add(1, Ordering::Relaxed) + 1).is_multiple_of(WRITES_PER_EVICTION) {
                    cache.evict(max);
                }
            }
            Ok(image)
        })
        .await?
    }
}

async fn fetch(client: &Client, url: &str) -> Result<Vec<u8>> {
    // The timeout covers the whole body
    let response = client.get(url).timeout(FETCH_TIMEOUT).send().await?.error_for_status()?;
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if bytes.len() + chunk.len() > MAX_BYTES {
            anyhow::bail!("Cover is larger than {} bytes", MAX_BYTES);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> Result<DynamicImage> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODED_BYTES);

    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(limits);
    let image = reader.decode()?;
    let (width, height) = KEPT_SIZE;
    if image.width() > width || image.height() > height {
        return Ok(image.thumbnail(width, height));
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::http_client;
    use image::ImageFormat;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(width, height).write_to(&mut bytes, ImageFormat::Png).unwrap();
        bytes.into_inner()
    }

    /// Answers every request with `status` and `body`, without a Content-Length
    async fn serve(status: &'static str, body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/cover", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let _ = socket.read(&mut [0; 2048]).await;
                let head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n\r\n");
                let _ = socket.write_all(head.as_bytes()).await;
                // Fails when the client hangs up at the size cap
                let _ = socket.write_all(&body).await;
            }
        });
        url
    }

    fn covers() -> Covers {
        Covers::new(http_client().unwrap())
    }

    #[tokio::test]
    async fn disk_cache_saves_fetches_and_heals() {
        let dir = crate::download::tests::temp_dir();
        let disk = DiskCache { dir: dir.clone(), extension: "img" };
        let mut covers = covers();
        covers.disk = Some((disk.clone(), 1 << 20));
        let url = serve("200 OK", png(40, 60)).await;
        let image = covers.load(&url).await.unwrap();
        assert_eq!((image.width(), image.height()), (40, 60));
        assert_eq!(std::fs::read(disk.path(&url)).unwrap(), png(40, 60));

        // A hit needs no server: nothing listens on port 1
        let offline = "http://127.0.0.1:1/cover";
        assert!(covers.load(offline).await.is_err());
        disk.write(offline, &png(40, 60));
        assert!(covers.load(offline).await.is_ok());

        // A damaged file is replaced
        disk.write(&url, b"junk");
        assert!(covers.load(&url).await.is_ok());
        assert_eq!(std::fs::read(disk.path(&url)).unwrap(), png(40, 60));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn the_cache_is_cut_only_now_and_then() {
        let dir = crate::download::tests::temp_dir();
        let disk = DiskCache { dir: dir.clone(), extension: "img" };
        let mut covers = covers();
        covers.disk = Some((disk.clone(), 1));
        let url = serve("200 OK", png(4, 6)).await;
        for n in 1..=WRITES_PER_EVICTION {
            // Also counted by the clones, which do the loading
            covers.clone().load(&format!("{url}?{n}")).await.unwrap();
            let left = std::fs::read_dir(&dir).unwrap().count();
            assert_eq!(left, if n < WRITES_PER_EVICTION { n } else { 0 });
        }
        covers.disk = Some((disk, 0));
        covers.load(&url).await.unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_size_cap_can_change() {
        let dir = crate::download::tests::temp_dir();
        let disk = DiskCache { dir: dir.clone(), extension: "img" };
        let mut covers = covers();
        // Without a cache there is nothing to limit
        covers.limit_disk(5);
        assert!(covers.disk.is_none());
        covers.disk = Some((disk.clone(), 100));
        disk.write("a", &[0; 10]);
        covers.limit_disk(5);
        assert_eq!(covers.disk.as_ref().unwrap().1, 5);
        let cut = (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            !disk.path("a").exists()
        });
        assert!(cut, "what is over the new cap goes at once");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn bad_covers_are_errors() {
        for (status, body) in [
            ("404 Not Found", png(4, 6)),
            ("200 OK", b"<html>not an image</html>".to_vec()),
            ("200 OK", png(4, 6)[..40].to_vec()),
            ("200 OK", Vec::new()),
        ] {
            let url = serve(status, body).await;
            assert!(covers().load(&url).await.is_err());
        }
    }

    #[tokio::test]
    async fn fetch_stops_at_the_size_cap() {
        let client = http_client().unwrap();
        let url = serve("200 OK", vec![0; MAX_BYTES]).await;
        assert_eq!(fetch(&client, &url).await.unwrap().len(), MAX_BYTES);
        let url = serve("200 OK", vec![0; MAX_BYTES + 1]).await;
        assert!(fetch(&client, &url).await.unwrap_err().to_string().contains("larger than"));
    }

    #[test]
    fn decode_limits_dimensions() {
        assert!(decode(&png(MAX_SIDE + 1, 1)).is_err());
        let image = decode(&png(1200, 1800)).unwrap();
        assert_eq!((image.width(), image.height()), KEPT_SIZE);
    }
}
