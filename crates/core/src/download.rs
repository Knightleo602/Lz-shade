//! HTTP downloads and checksums.

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::report::{Reporter, Unit};

const USER_AGENT: &str = concat!("lzshade/", env!("CARGO_PKG_VERSION"));

/// Small text responses, such as a release's JSON file.
const TEXT_LIMIT: u64 = 10 * 1024 * 1024;

/// Version checks run as the game starts, so a dead connection has to give
/// up quickly instead of holding the game up.
const TEXT_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
/// A backstop for big downloads, so a connection that stalls mid-body can't
/// hang a background download (and the lock it holds) forever. An hour
/// covers a 500 MB pack at about 140 KB/s.
const BODY_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// An HTTP client. `total` caps the whole request, body included; `body`
/// caps reading the body.
///
/// Every request is HTTPS, redirects included: nothing lzshade downloads is
/// checked against a signature, so the transport is what vouches for it.
fn agent(total: Option<Duration>, body: Option<Duration>) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .https_only(true)
        .timeout_global(total)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(RESPONSE_TIMEOUT))
        .timeout_recv_body(body)
        .build()
        .into()
}

/// The client for small text requests. One shared agent keeps connections
/// open between requests, so checking several repos on GitHub reuses one
/// TLS connection instead of opening one each.
fn text_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| agent(Some(TEXT_TIMEOUT), None))
}

/// The client for file downloads.
fn file_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| agent(None, Some(BODY_TIMEOUT)))
}

/// Fetches a small text resource.
pub fn get_text(url: &str) -> Result<String> {
    get_text_as(url, "*/*")
}

/// Fetches a small text resource, asking for the `accept` media type.
pub fn get_text_as(url: &str, accept: &str) -> Result<String> {
    let mut response = text_agent()
        .get(url)
        .header("Accept", accept)
        .call()
        .with_context(|| format!("fetching {url}"))?;
    response
        .body_mut()
        .with_config()
        .limit(TEXT_LIMIT)
        .read_to_string()
        .with_context(|| format!("reading {url}"))
}

/// Downloads `url` to `dest`.
///
/// The data goes to `dest.part` first and is renamed when complete, so a
/// cut-off download never looks finished.
pub fn download_file(url: &str, dest: &Path, reporter: &dyn Reporter) -> Result<()> {
    let mut response = file_agent()
        .get(url)
        .call()
        .with_context(|| format!("downloading {url}"))?;
    let total = response.body().content_length();

    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let part = part_path(dest);
    let mut out = BufWriter::new(
        File::create(&part).with_context(|| format!("creating {}", part.display()))?,
    );
    let mut reader = response.body_mut().as_reader();
    let mut buf = vec![0; 256 * 1024];
    let mut done = 0;
    loop {
        if reporter.cancelled() {
            drop(out);
            let _ = fs::remove_file(&part);
            reporter.progress_done();
            bail!("cancelled");
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err).with_context(|| format!("downloading {url}")),
        };
        out.write_all(&buf[..n])
            .with_context(|| format!("writing {}", part.display()))?;
        done += n as u64;
        reporter.progress(done, total, Unit::Bytes);
    }
    out.into_inner()
        .map_err(|err| err.into_error())
        .and_then(|file| file.sync_all())
        .with_context(|| format!("writing {}", part.display()))?;
    reporter.progress_done();

    fs::rename(&part, dest).with_context(|| format!("renaming {}", part.display()))?;
    Ok(())
}

fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        };
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_known_value() {
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn part_path_appends_suffix() {
        assert_eq!(
            part_path(Path::new("/cache/pack-1.0.zip")),
            Path::new("/cache/pack-1.0.zip.part")
        );
    }
}
