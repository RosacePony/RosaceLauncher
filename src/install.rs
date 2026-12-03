//! GitHub Releases lookup, download, extraction.

use crate::catalog::Title;
use crate::incremental;
use crate::state::Installed;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    name: Option<String>,
    published_at: Option<String>,
    body: Option<String>,
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    /// "sha256:<hex>", computed by GitHub when the file was uploaded.
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReleaseInfo {
    pub tag: String,
    pub name: String,
    pub published_at: Option<String>,
    pub notes: String,
    pub asset_name: String,
    pub size: u64,
    pub download_url: String,
    /// Expected SHA-256 of the file (lowercase hex), from GitHub.
    pub sha256: Option<String>,
    #[serde(skip)]
    pub(crate) manifest: Option<UpdateManifest>,
}

#[derive(Clone, Debug)]
pub(crate) struct UpdateManifest {
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

/// The lowercase hex SHA-256 in a GitHub asset digest ("sha256:<64 hex>").
pub fn parse_digest(digest: Option<&str>) -> Option<String> {
    let hex = digest?.strip_prefix("sha256:")?.to_ascii_lowercase();
    (hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit())).then_some(hex)
}

/// Lowercase hex of a SHA-256 hash.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Clone, Debug, Serialize)]
pub struct Progress {
    pub id: String,
    pub stage: &'static str, // "check" | "download" | "extract" | "done"
    pub downloaded: u64,
    pub total: u64,
}

pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("RosaceLauncher/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .expect("http client")
}

fn allowed_asset_url(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty() && url.password().is_none() && url.port().is_none()
        && matches!(url.host_str(), Some("github.com" | "release-assets.githubusercontent.com" | "objects.githubusercontent.com"))
}

fn asset_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("RosaceLauncher/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 || !allowed_asset_url(attempt.url()) {
                attempt.error("Untrusted release asset redirect")
            } else {
                attempt.follow()
            }
        }))
        .build().expect("release asset client")
}

fn asset_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| allowed_asset_url(&url) && url.host_str() == Some("github.com"))
}

fn find_manifest(assets: &[GhAsset], archive: &GhAsset) -> Option<UpdateManifest> {
    if !archive.name.to_ascii_lowercase().ends_with(".zip") {
        return None;
    }
    parse_digest(archive.digest.as_deref())?;
    let name = format!("{}.update.json", archive.name);
    let mut matching = assets.iter().filter(|asset| asset.name == name);
    let sidecar = matching.next()?;
    if matching.next().is_some() || !asset_url(&sidecar.browser_download_url)
        || sidecar.size == 0 || sidecar.size > incremental::MAX_MANIFEST
    {
        return None;
    }
    Some(UpdateManifest {
        url: sidecar.browser_download_url.clone(),
        size: sidecar.size,
        sha256: parse_digest(sidecar.digest.as_deref())?,
    })
}

pub async fn latest_release(client: &reqwest::Client, title: &Title) -> Result<ReleaseInfo, String> {
    let build = title
        .build()
        .ok_or_else(|| format!("{} is not available on {}", title.name, crate::catalog::PLATFORM))?;
    let url = format!("https://api.github.com/repos/{}/releases/latest", title.repo);
    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Network error: {e}"))?;
    match resp.status().as_u16() {
        200 => {}
        404 => return Err("No public release yet".into()),
        403 | 429 => return Err("GitHub rate limit reached, try again later".into()),
        s => return Err(format!("GitHub answered HTTP {s}")),
    }
    let rel: GhRelease = resp.json().await.map_err(|e| e.to_string())?;
    let re = regex::Regex::new(&build.asset).map_err(|e| e.to_string())?;
    let asset = rel
        .assets
        .iter()
        .find(|a| !a.name.ends_with(".update.json") && re.is_match(&a.name))
        .ok_or_else(|| format!("Release {} has no file matching {}", rel.tag_name, build.asset))?;
    if !asset_url(&asset.browser_download_url) {
        return Err("Untrusted release asset URL".into());
    }
    let sha256 = parse_digest(asset.digest.as_deref());
    if asset.digest.as_ref().is_some_and(|digest| !digest.is_empty()) && sha256.is_none() {
        return Err("Invalid GitHub archive digest".into());
    }
    Ok(ReleaseInfo {
        name: rel.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| rel.tag_name.clone()),
        tag: rel.tag_name,
        published_at: rel.published_at,
        notes: rel.body.unwrap_or_default(),
        asset_name: asset.name.clone(),
        size: asset.size,
        download_url: asset.browser_download_url.clone(),
        sha256,
        manifest: (title.category == "game").then(|| find_manifest(&rel.assets, asset)).flatten(),
    })
}

/// Download, extract and swap in the latest release. Old install is only replaced once
/// the new one is fully extracted and its executable found.
pub async fn install(
    client: &reqwest::Client,
    data_dir: &Path,
    title: &Title,
    on_progress: &(dyn Fn(Progress) + Send + Sync),
) -> Result<Installed, String> {
    let info = latest_release(client, title).await?;
    install_release(&asset_client(), data_dir, title, info, on_progress).await
}

async fn install_release(
    client: &reqwest::Client,
    data_dir: &Path,
    title: &Title,
    info: ReleaseInfo,
    on_progress: &(dyn Fn(Progress) + Send + Sync),
) -> Result<Installed, String> {
    let exe = title.build().ok_or("Not available on this platform")?.executable.replace('\\', "/");
    if exe.split('/').any(|p| p.is_empty() || p == "." || p == ".." || p.contains(':')) {
        return Err("Unsafe executable path".into());
    }
    let games = data_dir.join("games");
    fs::create_dir_all(&games).map_err(|e| e.to_string())?;
    is_real_dir_if_present(&games)?;
    let target = games.join(&title.id);
    let backup = games.join(format!(".{}.backup", title.id));
    let lock = fs::OpenOptions::new().write(true).create(true).truncate(false)
        .open(games.join(format!(".{}.lock", title.id))).map_err(|e| e.to_string())?;
    lock.try_lock().map_err(|e| format!("Game install is busy: {e}"))?;
    recover_install(&target, &backup)?;
    let existing = is_real_dir_if_present(&target)?;
    let progress = |stage, downloaded, total| on_progress(Progress { id: title.id.clone(), stage, downloaded, total });
    let new_attempt = || tempfile::Builder::new().prefix(".install-").tempdir_in(&games).map_err(|e| e.to_string());
    let mut work = new_attempt()?;
    let mut result = None;
    if existing && info.manifest.is_some() {
        match incremental::stage(client, &info, &target, work.path(), &exe, progress).await {
            Ok(bytes) => result = Some(bytes),
            Err(e) => {
                eprintln!("{}: incremental update unavailable ({e}); downloading full archive", title.id);
                work.close().map_err(|e| format!("Could not clean incremental staging: {e}"))?;
                work = new_attempt()?;
            }
        }
    }
    let staging = work.path().join("staging");
    let (downloaded, total) = match result {
        Some(bytes) => bytes,
        None => {
            download_full(client, &info, work.path(), &exe, progress).await?;
            (info.size, info.size)
        }
    };
    if incremental::regular_file(&staging, &exe).is_none() {
        return Err(format!("'{exe}' not found in {}", info.asset_name));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(staging.join(&exe), fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    promote(&staging, &target, &backup)?;
    progress("done", downloaded, total);
    Ok(Installed {
        version: info.tag,
        asset: info.asset_name,
        installed_at: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
    })
}

async fn download_full(
    client: &reqwest::Client,
    info: &ReleaseInfo,
    work: &Path,
    exe: &str,
    progress: impl Fn(&'static str, u64, u64),
) -> Result<(), String> {
    progress("download", 0, info.size);
    let resp = client.get(&info.download_url).header(reqwest::header::ACCEPT_ENCODING, "identity")
        .send().await.map_err(|e| format!("Download failed: {e}"))?;
    incremental::check_response(&resp, reqwest::StatusCode::OK, info.size)?;
    let part = work.join("archive");
    let mut file = tokio::fs::File::create_new(&part).await.map_err(|e| e.to_string())?;
    let mut stream = resp.bytes_stream();
    let mut downloaded = 0u64;
    let mut hasher = Sha256::new();
    let mut last = Instant::now();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("Download interrupted: {e}"))?;
        downloaded = downloaded.checked_add(chunk.len() as u64).filter(|n| *n <= info.size)
            .ok_or("Download exceeds expected size")?;
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        hasher.update(&chunk);
        if last.elapsed() > Duration::from_millis(120) {
            progress("download", downloaded, info.size);
            last = Instant::now();
        }
    }
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);
    if downloaded != info.size {
        return Err("Archive size mismatch; nothing was installed".into());
    }
    let got = hex(&hasher.finalize());
    match &info.sha256 {
        Some(want) if *want != got => return Err("Archive SHA-256 mismatch; nothing was installed".into()),
        Some(_) => {}
        // Compatibility with legacy releases for which GitHub returns no digest.
        None => eprintln!("GitHub gave no checksum for {}; using legacy download", info.asset_name),
    }
    progress("extract", downloaded, info.size);
    let staging = work.join("staging");
    let asset = info.asset_name.clone();
    let exe = exe.to_owned();
    tokio::task::spawn_blocking(move || {
        extract(&part, &asset, &staging)?;
        if incremental::regular_file(&staging, &exe).is_none() {
            flatten_single_dir(&staging)?;
        }
        Ok(())
    }).await.map_err(|e| e.to_string())?
}

fn recover_install(target: &Path, backup: &Path) -> Result<(), String> {
    if is_real_dir_if_present(backup)? {
        if is_real_dir_if_present(target)? {
            fs::remove_dir_all(backup).map_err(|e| format!("Could not clean previous version: {e}"))?;
        } else {
            fs::rename(backup, target).map_err(|e| format!("Could not restore previous version: {e}"))?;
        }
    }
    Ok(())
}

fn is_real_dir_if_present(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !is_link(&m) => Ok(true),
        Ok(_) => Err(format!("Expected a regular directory: {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

pub(crate) fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT, including directory junctions.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

fn promote(staging: &Path, target: &Path, backup: &Path) -> Result<(), String> {
    let had_old = is_real_dir_if_present(target)?;
    if had_old {
        fs::rename(target, backup)
            .map_err(|e| format!("Could not move old version (is the game running?): {e}"))?;
    }
    if let Err(e) = fs::rename(staging, target) {
        if had_old {
            fs::rename(backup, target).map_err(|restore| {
                format!("Update could not be activated: {e}; could not restore previous version from {}: {restore}", backup.display())
            })?;
        }
        return Err(format!("Update could not be activated: {e}"));
    }
    if had_old {
        // A locked old file shouldn't turn a successful promotion into a failed update.
        let _ = fs::remove_dir_all(backup);
    }
    Ok(())
}

fn extract(archive: &Path, asset_name: &str, dest: &Path) -> Result<(), String> {
    if dest.exists() {
        fs::remove_dir_all(dest).map_err(|e| e.to_string())?;
    }
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let lower = asset_name.to_ascii_lowercase();
    if lower.ends_with(".zip") {
        let mut zip = zip::ZipArchive::new(fs::File::open(archive).map_err(|e| e.to_string())?)
            .map_err(|e| format!("Bad zip: {e}"))?;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
            // enclosed_name rejects absolute paths and "..": no zip-slip.
            let Some(rel) = entry.enclosed_name() else { continue };
            let out = dest.join(rel);
            if entry.is_dir() {
                fs::create_dir_all(&out).map_err(|e| e.to_string())?;
                continue;
            }
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut f = fs::File::create(&out).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut f).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&out, fs::Permissions::from_mode(mode));
            }
        }
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        let gz = flate2::read::GzDecoder::new(fs::File::open(archive).map_err(|e| e.to_string())?);
        // tar's unpack refuses entries escaping dest.
        tar::Archive::new(gz).unpack(dest).map_err(|e| format!("Bad archive: {e}"))?;
    } else {
        // Single file release (.exe, .AppImage...). The asset name must be one basename.
        if asset_name.is_empty() || asset_name == "." || asset_name == ".." || asset_name.contains(['/', '\\', ':']) {
            return Err("Unsafe release asset name".into());
        }
        fs::copy(archive, dest.join(asset_name)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Archives often wrap everything in one top folder; move its contents up.
fn flatten_single_dir(dest: &Path) -> Result<(), String> {
    let entries: Vec<PathBuf> = fs::read_dir(dest)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    if entries.len() != 1 || !is_real_dir_if_present(&entries[0]).unwrap_or(false) {
        return Ok(());
    }
    // Use a sibling in the private work directory, not a path the archive could occupy.
    let tmp = dest.with_file_name("flatten");
    fs::rename(&entries[0], &tmp).map_err(|e| e.to_string())?;
    for e in fs::read_dir(&tmp).map_err(|e| e.to_string())? {
        let p = e.map_err(|e| e.to_string())?.path();
        fs::rename(&p, dest.join(p.file_name().unwrap())).map_err(|e| e.to_string())?;
    }
    fs::remove_dir(&tmp).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    include!("install_http.rs");

    #[test]
    fn recovery_restores_old_install_if_promotion_was_interrupted() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("game");
        let backup = root.path().join(".game.backup");
        fs::create_dir(&backup).unwrap();
        fs::write(backup.join("old.exe"), b"old").unwrap();
        recover_install(&target, &backup).unwrap();
        assert_eq!(fs::read(target.join("old.exe")).unwrap(), b"old");
        assert!(!backup.exists());
    }

    #[test]
    fn failed_promotion_restores_old_install() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("game");
        let backup = root.path().join(".game.backup");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("old.exe"), b"old").unwrap();
        assert!(promote(&root.path().join("missing"), &target, &backup).is_err());
        assert_eq!(fs::read(target.join("old.exe")).unwrap(), b"old");
        assert!(!backup.exists());
    }

    #[test]
    fn digests_parse_and_hash_matches() {
        let h = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(parse_digest(Some(&format!("sha256:{}", h.to_uppercase()))).as_deref(), Some(h));
        assert_eq!(parse_digest(Some("md5:abc")), None);
        assert_eq!(parse_digest(Some("sha256:xyz")), None);
        assert_eq!(parse_digest(None), None);
        // SHA-256 of nothing.
        assert_eq!(hex(&Sha256::new().finalize()), h);
    }

    /// Real network test: installs ripgrep's Windows/Linux release (archive with a top folder).
    /// Run with: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn installs_real_github_release() {
        let catalog = crate::catalog::parse(
            r#"{"titles":[{"id":"rg","name":"ripgrep","repo":"BurntSushi/ripgrep","platforms":{
              "windows":{"asset":"x86_64-pc-windows-msvc\\.zip$","executable":"rg.exe"},
              "linux":{"asset":"x86_64-unknown-linux-musl\\.tar\\.gz$","executable":"rg"}}}]}"#,
        )
        .unwrap();
        let dir = std::env::temp_dir().join("rosace-launcher-test");
        let _ = fs::remove_dir_all(&dir);
        let client = client();
        let stages = std::sync::Mutex::new(Vec::new());
        let installed = install(&client, &dir, &catalog.titles[0], &|p| stages.lock().unwrap().push(p.stage))
            .await
            .unwrap();
        let exe = dir.join("games/rg").join(&catalog.titles[0].build().unwrap().executable);
        assert!(exe.is_file(), "missing {exe:?}");
        let out = std::process::Command::new(&exe).arg("--version").output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("ripgrep"));
        assert_eq!(stages.lock().unwrap().last(), Some(&"done"));
        println!("installed {}", installed.version);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The catalog points Claws & Magic at the PUBLIC binaries-only repo (the source repo is private)
    /// and keeps its id, so existing installs in games/claws-and-magic update in place.
    #[test]
    fn claws_and_magic_installs_from_public_builds_repo() {
        let catalog = crate::catalog::parse(include_str!("../catalog.json")).unwrap();
        let title = catalog.titles.iter().find(|t| t.id == "claws-and-magic").expect("catalog entry");
        assert_eq!(title.repo, "RosacePony/ClawsAndMagic-builds");
        let re = regex::Regex::new(&title.build().unwrap().asset).unwrap();
        assert!(re.is_match("ClawsAndMagic-windows-v0.4.1.zip"));
    }

    /// Real network test (light): resolves the latest Claws & Magic release asset from the builds
    /// repo and checks the download URL answers. Run with: cargo test resolves_claws -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn resolves_claws_and_magic_latest_asset() {
        let catalog = crate::catalog::parse(include_str!("../catalog.json")).unwrap();
        let title = catalog.titles.iter().find(|t| t.id == "claws-and-magic").expect("catalog entry");
        let c = client();
        let info = latest_release(&c, title).await.unwrap();
        assert!(info.tag.starts_with('v') && info.size > 1_000_000 && info.sha256.is_some(), "{info:?}");
        assert!(info.download_url.starts_with("https://github.com/RosacePony/ClawsAndMagic-builds/releases/download/"), "{}", info.download_url);
        let resp = c.head(&info.download_url).send().await.unwrap();
        assert!(resp.status().is_success(), "HEAD {} -> {}", info.download_url, resp.status());
        println!("{} {} ({} bytes) -> {}", info.tag, info.asset_name, info.size, info.download_url);
    }

    /// Real network test: installs Claws & Magic from the bundled catalog (latest GitHub release,
    /// ~230 MB) and checks the installed game answers `--version`.
    /// Run with: cargo test installs_claws -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn installs_claws_and_magic_from_catalog() {
        let catalog = crate::catalog::parse(include_str!("../catalog.json")).unwrap();
        let title = catalog.titles.iter().find(|t| t.id == "claws-and-magic").expect("catalog entry");
        let dir = std::env::temp_dir().join("rosace-launcher-test-cm");
        let _ = fs::remove_dir_all(&dir);
        let installed = install(&client(), &dir, title, &|_| {}).await.unwrap();
        let game = dir.join("games/claws-and-magic");
        let exe = game.join(&title.build().unwrap().executable);
        assert!(exe.is_file(), "missing {exe:?}");
        assert!(game.join("assets/characters").is_dir(), "assets not installed next to the exe");
        let out = std::process::Command::new(&exe).arg("--version").current_dir(&game).output().unwrap();
        let v = String::from_utf8_lossy(&out.stdout);
        assert!(v.contains("Claws & Magic"), "{v}");
        assert!(installed.version.trim_start_matches('v') == v.trim().rsplit(' ').next().unwrap(), "{} vs {v}", installed.version);
        println!("installed {} -> {}", installed.version, v.trim());
        let _ = fs::remove_dir_all(&dir);
    }
}
