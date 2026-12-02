//! HTTP (with retries and byte ranges) and anonymous FTP.

use crate::util;
use anyhow::{Context, Result, anyhow, bail};
use std::io::Read;
use std::path::Path;
use std::time::Duration;

/// Generic client name: we never send personal details to data providers.
const USER_AGENT: &str = concat!("subsurface-explorer-ingest/", env!("CARGO_PKG_VERSION"));
const ATTEMPTS: u32 = 5;

pub struct Http {
    agent: ureq::Agent,
}

impl Http {
    pub fn new() -> Self {
        let agent = ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(180)))
            .build()
            .into();
        Self { agent }
    }

    /// GET with retries on transport errors, 429 and 5xx. 4xx fails at once.
    fn call(
        &self,
        url: &str,
        range: Option<(u64, u64)>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        let mut last = None;
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(util::backoff(attempt));
            }
            let mut req = self.agent.get(url);
            if let Some((a, b)) = range {
                req = req.header("Range", format!("bytes={a}-{}", b - 1));
            }
            match req.call() {
                Ok(r) => return Ok(r),
                Err(ureq::Error::StatusCode(c)) if c != 429 && c < 500 => {
                    bail!("HTTP {c} for {url}")
                }
                Err(e) => last = Some(e),
            }
        }
        Err(anyhow!(
            "{} after {ATTEMPTS} attempts: {url}",
            last.unwrap()
        ))
    }

    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let mut r = self.call(url, None)?;
        Ok(r.body_mut().with_config().limit(2 << 30).read_to_vec()?)
    }

    pub fn get_json(&self, url: &str) -> Result<serde_json::Value> {
        let b = self.get_bytes(url)?;
        let v: serde_json::Value =
            serde_json::from_slice(&b).with_context(|| format!("JSON from {url}"))?;
        if let Some(e) = v.get("error") {
            bail!("service error from {url}: {e}");
        }
        Ok(v)
    }

    /// Stream a whole resource into `path` atomically. Returns bytes written.
    pub fn download(&self, url: &str, path: &Path) -> Result<u64> {
        let mut last = None;
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(util::backoff(attempt));
            }
            let r = self.call(url, None)?;
            let expect = r
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
            match util::copy_atomic(path, &mut r.into_body().into_reader()) {
                Ok(n) if expect.is_none_or(|e| e == n) => return Ok(n),
                Ok(n) => last = Some(anyhow!("short read: {n} of {expect:?} bytes")),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap().context(format!("download {url}")))
    }

    /// Reader over bytes `[start, end)` of `url`. Verifies the server honoured the range.
    pub fn range(&self, url: &str, start: u64, end: u64) -> Result<Box<dyn Read + Send>> {
        let r = self.call(url, Some((start, end)))?;
        if r.status().as_u16() != 206 {
            bail!(
                "server ignored Range request (HTTP {}) for {url}",
                r.status()
            );
        }
        Ok(Box::new(r.into_body().into_reader().take(end - start)))
    }

    /// Total length of a resource that supports ranges (from a 1-byte range request).
    pub fn length(&self, url: &str) -> Result<u64> {
        let r = self.call(url, Some((0, 1)))?;
        let cr = r
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| anyhow!("no Content-Range from {url}"))?;
        cr.rsplit('/')
            .next()
            .and_then(|t| t.trim().parse().ok())
            .ok_or_else(|| anyhow!("bad Content-Range {cr:?}"))
    }
}

/// Download `dir/name` from an anonymous FTP server into `out`; verifies size.
pub fn ftp_download(host: &str, dir: &str, name: &str, out: &Path) -> Result<u64> {
    use suppaftp::{FtpError, FtpStream, types::FileType};
    let mut last = None;
    for attempt in 0..ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(util::backoff(attempt));
        }
        let res = (|| -> Result<u64> {
            let mut ftp = FtpStream::connect((host, 21))?;
            ftp.login("anonymous", "anonymous")?;
            ftp.transfer_type(FileType::Binary)?;
            ftp.cwd(dir)?;
            let size = ftp.size(name)? as u64;
            let n = ftp.retr(name, |r| {
                util::copy_atomic(out, r)
                    .map_err(|e| FtpError::ConnectionError(std::io::Error::other(e)))
            })?;
            let _ = ftp.quit();
            if n != size {
                bail!("FTP short read: {n} of {size} bytes");
            }
            Ok(n)
        })();
        match res {
            Ok(n) => return Ok(n),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap().context(format!("ftp://{host}{dir}/{name}")))
}
