//! Verified reconstruction from an authenticated ZIP sidecar. Offsets point to raw ZIP payloads.

use crate::install::{hex, is_link, ReleaseInfo};
use flate2::{Decompress, FlushDecompress, Status};
use reqwest::{header, Client, StatusCode};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{btree_map, BTreeMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

pub(crate) const MAX_MANIFEST: u64 = 8 * 1024 * 1024;
const MAX_ENTRIES: usize = 50_000;
const MAX_UNPACKED: u64 = 128 * 1024 * 1024 * 1024;
const MAX_REQUESTS: usize = 64;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    archive_size: u64,
    archive_sha256: String,
    files: Vec<Entry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    size: u64,
    sha256: String,
    offset: u64,
    compressed_size: u64,
    method: u16,
}

/// Restrict manifest names to a portable ASCII subset so comparisons catch filesystem aliases.
fn validate_path(path: &str) -> Result<(), String> {
    let bad = || format!("Unsafe manifest path: {path:?}");
    if path.len() > 1024 || path.bytes().filter(|b| *b == b'/').count() >= 32 {
        return Err(bad());
    }
    for component in path.split('/') {
        let stem = component
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ')
            .to_ascii_uppercase();
        let reserved = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
        if component.is_empty()
            || component.len() > 255
            || component.ends_with(['.', ' '])
            || reserved
            || !component
                .bytes()
                .all(|b| (b' '..=b'~').contains(&b) && !b"\\:<>\"|?*~".contains(&b))
        {
            return Err(bad());
        }
    }
    Ok(())
}

fn parse_manifest(
    bytes: &[u8],
    archive_size: u64,
    archive_sha256: &str,
    exe: &str,
) -> Result<Manifest, String> {
    let manifest: Manifest =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid update manifest: {e}"))?;
    if manifest.schema != 1
        || manifest.archive_size != archive_size
        || manifest.archive_sha256 != archive_sha256
        || manifest.files.is_empty()
        || manifest.files.len() > MAX_ENTRIES
    {
        return Err("Unsupported update manifest or archive binding mismatch".into());
    }
    let mut names = BTreeMap::<String, (&str, bool)>::new();
    let mut ranges = Vec::new();
    let mut size = 0u64;
    for entry in &manifest.files {
        validate_path(&entry.path)?;
        let mut path = entry.path.as_str();
        let mut file = true;
        loop {
            match names.entry(path.to_ascii_lowercase()) {
                btree_map::Entry::Vacant(slot) => {
                    slot.insert((path, file));
                }
                btree_map::Entry::Occupied(slot) if !file && *slot.get() == (path, false) => {}
                _ => return Err(format!("Conflicting update path: {path}")),
            }
            let Some((parent, _)) = path.rsplit_once('/') else {
                break;
            };
            path = parent;
            file = false;
        }
        let end = entry
            .offset
            .checked_add(entry.compressed_size)
            .ok_or("Overflowing ZIP range")?;
        if end > archive_size
            || entry.offset < 30
            || !matches!(entry.method, 0 | 8)
            || (entry.method == 0 && entry.size != entry.compressed_size)
            || (entry.method == 8 && entry.compressed_size == 0)
            || entry.sha256.len() != 64
            || !entry
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(format!("Invalid ZIP range or checksum for {}", entry.path));
        }
        if entry.compressed_size != 0 {
            ranges.push((entry.offset, end));
        }
        size = size
            .checked_add(entry.size)
            .filter(|n| *n <= MAX_UNPACKED)
            .ok_or("Update output too large")?;
    }
    ranges.sort_unstable();
    if ranges.windows(2).any(|p| p[0].1 > p[1].0) {
        return Err("Overlapping ZIP ranges".into());
    }
    if !manifest.files.iter().any(|entry| entry.path == exe) {
        return Err("Executable is missing from update manifest".into());
    }
    Ok(manifest)
}

/// `relative` must already be a normalized, safe path. Never traverse local reparse points.
pub(crate) fn regular_file(root: &Path, relative: &str) -> Option<File> {
    let mut path = root.to_path_buf();
    let mut parts = relative.split('/').peekable();
    let root_meta = fs::symlink_metadata(root).ok()?;
    if !root_meta.is_dir() || is_link(&root_meta) {
        return None;
    }
    while let Some(part) = parts.next() {
        path.push(part);
        let meta = fs::symlink_metadata(&path).ok()?;
        if is_link(&meta)
            || (parts.peek().is_some() && !meta.is_dir())
            || (parts.peek().is_none() && !meta.is_file())
        {
            return None;
        }
    }
    File::open(path).ok()
}

struct VerifiedOutput<'a> {
    file: File,
    remaining: u64,
    hash: Sha256,
    expected: &'a str,
}

impl<'a> VerifiedOutput<'a> {
    fn new(dest: &Path, entry: &'a Entry) -> Result<Self, String> {
        let file = File::create_new(dest).map_err(|e| e.to_string())?;
        Ok(Self {
            file,
            remaining: entry.size,
            hash: Sha256::new(),
            expected: &entry.sha256,
        })
    }

    fn write(&mut self, data: &[u8]) -> Result<(), String> {
        self.remaining = self
            .remaining
            .checked_sub(data.len() as u64)
            .ok_or("Decoded file exceeds expected size")?;
        self.file.write_all(data).map_err(|e| e.to_string())?;
        self.hash.update(data);
        Ok(())
    }

    fn finish(self) -> Result<(), String> {
        if self.remaining != 0 || hex(&self.hash.finalize()) != self.expected {
            return Err("File size or SHA-256 mismatch".into());
        }
        Ok(())
    }

    fn copy(&mut self, mut source: impl Read) -> Result<(), String> {
        let mut buf = [0; 32 * 1024];
        loop {
            let n = source.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                return Ok(());
            }
            self.write(&buf[..n])?;
        }
    }
}

fn stage_local(manifest: Manifest, target: &Path, staging: &Path) -> Result<Vec<Entry>, String> {
    let mut missing = Vec::new();
    for entry in manifest.files {
        let dest = staging.join(&entry.path);
        fs::create_dir_all(dest.parent().expect("file under staging"))
            .map_err(|e| e.to_string())?;
        if entry.compressed_size == 0 {
            VerifiedOutput::new(&dest, &entry)?.finish()?;
            continue;
        }
        if let Some(file) = regular_file(target, &entry.path) {
            if let Ok(meta) = file.metadata() {
                if meta.len() == entry.size {
                    let mut out = VerifiedOutput::new(&dest, &entry)?;
                    if out.copy(file).and_then(|_| out.finish()).is_ok() {
                        #[cfg(unix)]
                        preserve_exec_bits(&dest, meta.permissions())?;
                        continue;
                    }
                    fs::remove_file(&dest).map_err(|e| e.to_string())?;
                }
            }
        }
        missing.push(entry);
    }
    Ok(missing)
}

#[cfg(unix)]
fn preserve_exec_bits(dest: &Path, permissions: fs::Permissions) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut current = fs::metadata(dest).map_err(|e| e.to_string())?.permissions();
    current.set_mode(current.mode() | (permissions.mode() & 0o111));
    fs::set_permissions(dest, current).map_err(|e| e.to_string())
}

fn decode_entry(source: &Path, dest: &Path, entry: &Entry) -> Result<(), String> {
    let file = File::open(source).map_err(|e| e.to_string())?;
    let mut output = VerifiedOutput::new(dest, entry)?;
    if entry.method == 0 {
        output.copy(file)?;
    } else {
        let mut input = BufReader::new(file);
        let mut decoder = Decompress::new(false);
        let mut buf = [0; 32 * 1024];
        loop {
            let available = input.fill_buf().map_err(|e| e.to_string())?;
            let (before_in, before_out) = (decoder.total_in(), decoder.total_out());
            let status = decoder
                .decompress(available, &mut buf, FlushDecompress::None)
                .map_err(|e| e.to_string())?;
            let read = (decoder.total_in() - before_in) as usize;
            let written = (decoder.total_out() - before_out) as usize;
            input.consume(read);
            output.write(&buf[..written])?;
            if status == Status::StreamEnd && decoder.total_in() == entry.compressed_size {
                break;
            }
            if status == Status::StreamEnd || (read == 0 && written == 0) {
                return Err("Invalid or truncated deflate range".into());
            }
        }
    }
    output.finish()
}

pub(crate) fn check_response(
    response: &reqwest::Response,
    status: StatusCode,
    size: u64,
) -> Result<(), String> {
    if response.status() != status
        || response
            .headers()
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .any(|v| v.as_bytes() != b"identity")
        || response.content_length().is_some_and(|n| n != size)
    {
        return Err(format!(
            "Unexpected asset response (HTTP {})",
            response.status()
        ));
    }
    Ok(())
}

pub(crate) async fn stage(
    client: &Client,
    info: &ReleaseInfo,
    target: &Path,
    work: &Path,
    exe: &str,
    progress: impl Fn(&'static str, u64, u64),
) -> Result<(u64, u64), String> {
    let sidecar = info.manifest.as_ref().ok_or("No update manifest")?;
    if sidecar.size == 0 || sidecar.size > MAX_MANIFEST {
        return Err("Manifest exceeds size limit".into());
    }
    let archive_size = info.size;
    let archive_sha256 = info.sha256.clone().ok_or("Missing archive digest")?;
    progress("check", 0, 0);
    let mut resp = client
        .get(&sidecar.url)
        .header(header::ACCEPT_ENCODING, "identity")
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    check_response(&resp, StatusCode::OK, sidecar.size)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len() as u64 + chunk.len() as u64 > sidecar.size {
            return Err("Update manifest exceeds expected size".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() as u64 != sidecar.size || hex(&Sha256::digest(&bytes)) != sidecar.sha256 {
        return Err("Update manifest size or SHA-256 mismatch".into());
    }
    let staging = work.join("staging");
    let compressed = work.join("compressed");
    let target_dir = target.to_owned();
    let staging_dir = staging.clone();
    let executable = exe.to_owned();
    let missing = tokio::task::spawn_blocking(move || {
        let manifest = parse_manifest(&bytes, archive_size, &archive_sha256, &executable)?;
        stage_local(manifest, &target_dir, &staging_dir)
    })
    .await
    .map_err(|e| e.to_string())??;
    let total = missing.iter().map(|file| file.compressed_size).sum::<u64>();
    if missing.len() > MAX_REQUESTS
        || total.saturating_add(sidecar.size) >= info.size - info.size / 10
    {
        return Err("Update ranges would not save enough bandwidth".into());
    }
    let mut downloaded = 0;
    let mut last = Instant::now();
    progress("download", 0, total);
    for entry in missing {
        let end = entry.offset + entry.compressed_size - 1;
        let range = format!("bytes={}-{}", entry.offset, end);
        let expected = format!("bytes {}-{}/{}", entry.offset, end, info.size);
        let mut resp = client
            .get(&info.download_url)
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::RANGE, range)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        check_response(&resp, StatusCode::PARTIAL_CONTENT, entry.compressed_size)?;
        let mut headers = resp.headers().get_all(header::CONTENT_RANGE).iter();
        if headers.next().map(|h| h.as_bytes()) != Some(expected.as_bytes())
            || headers.next().is_some()
        {
            return Err("Incorrect Content-Range for ZIP asset".into());
        }
        let mut file = tokio::fs::File::create(&compressed)
            .await
            .map_err(|e| e.to_string())?;
        let mut remaining = entry.compressed_size;
        while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
            remaining = remaining
                .checked_sub(chunk.len() as u64)
                .ok_or("ZIP range exceeds expected length")?;
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
            downloaded += chunk.len() as u64;
            if last.elapsed() > Duration::from_millis(120) {
                progress("download", downloaded, total);
                last = Instant::now();
            }
        }
        if remaining != 0 {
            return Err("Truncated ZIP range".into());
        }
        file.flush().await.map_err(|e| e.to_string())?;
        drop(file);
        let source = compressed.clone();
        let dest = staging.join(&entry.path);
        tokio::task::spawn_blocking(move || decode_entry(&source, &dest, &entry))
            .await
            .map_err(|e| e.to_string())??;
    }
    progress("extract", downloaded, total);
    Ok((downloaded, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_rejects_bad_binding_collisions_and_invalid_ranges() {
        let entry = |path, offset: u64| {
            serde_json::json!({"path":path,"offset":offset,"size":2,
            "compressed_size":2,"method":0,"sha256":"a".repeat(64)})
        };
        let exe = || entry("game.exe", 30);
        let manifest = |second, archive_size| {
            serde_json::to_vec(&serde_json::json!({
                "schema":1,"archive_size":archive_size,"archive_sha256":"b".repeat(64),
                "files":[exe(),second],
            }))
            .unwrap()
        };
        let parse = |bytes: Vec<u8>| parse_manifest(&bytes, 4000, &"b".repeat(64), "game.exe");
        assert!(parse(manifest(entry("data/a", 1024), 4000)).is_ok());
        assert!(parse(manifest(entry("data/a", 1024), 4001)).is_err());
        for bad in [
            entry("GAME.EXE", 1024),
            entry("game.exe/child", 1024),
            entry("../elsewhere", 1024),
            entry("overlap", 31),
            entry("outside", 3999),
            entry("overflow", u64::MAX),
        ] {
            assert!(parse(manifest(bad, 4000)).is_err());
        }
        let mut method = entry("unsupported", 1024);
        method["method"] = 99.into();
        assert!(parse(manifest(method, 4000)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn local_reuse_does_not_follow_links() {
        let root = tempfile::tempdir().unwrap();
        let installed = root.path().join("game");
        let other = root.path().join("outside");
        fs::create_dir(&installed).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(other.join("a"), b"content").unwrap();
        std::os::unix::fs::symlink(&other, installed.join("link")).unwrap();
        std::os::unix::fs::symlink(other.join("a"), installed.join("a")).unwrap();
        assert!(regular_file(&installed, "link/a").is_none());
        assert!(regular_file(&installed, "a").is_none());
    }

    #[test]
    fn portable_path_validation() {
        for path in [
            "../game",
            "/game",
            "C:/game",
            "a\\b",
            "a//b",
            "a/./b",
            "a/b.",
            "a/b ",
            "aux.txt",
            "com1/ok",
            "PROGRA~1/x",
            "a:stream",
            "a/CONIN$",
        ] {
            assert!(validate_path(path).is_err(), "accepted {path}");
        }
        assert!(validate_path("Game_Data/bin with spaces.so").is_ok());
    }
}
