use std::io::{Cursor, Write};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use zip::write::SimpleFileOptions;

#[derive(Clone, Copy)]
enum ServerMode {
    Normal,
    IgnoreRange,
    BadContentRange,
    BadRangeBytes,
    BadManifestBytes,
    BadArchive,
}

struct Scenario {
    info: ReleaseInfo,
    reused: Vec<u8>,
    blob: Vec<u8>,
    expected_ranges: Vec<String>,
    requests: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Scenario {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn scenario(mode: ServerMode) -> Scenario {
    let mut random = 0x1234_5678u32;
    let reused: Vec<u8> = (0..4096)
        .map(|_| {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            random as u8
        })
        .collect();
    let blob = b"aaaaaaaaaaaaaaaaaaa changed and compressed".repeat(4096);
    let files: [(&str, &[u8], zip::CompressionMethod); 4] = [
        ("game.bin", b"new", zip::CompressionMethod::Stored),
        ("data/reuse.dat", &reused, zip::CompressionMethod::Stored),
        ("data/new.dat", &blob, zip::CompressionMethod::Deflated),
        ("empty", b"", zip::CompressionMethod::Stored),
    ];
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes, method) in files {
        writer
            .start_file(
                format!("wrapper/{name}"),
                SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    let zip = writer.finish().unwrap().into_inner();
    let digest = hex(&Sha256::digest(&zip));
    let mut listing = zip::ZipArchive::new(Cursor::new(&zip)).unwrap();
    let mut entries = Vec::new();
    let mut expected_ranges = Vec::new();
    for (name, bytes, _) in files {
        let entry = listing.by_name(&format!("wrapper/{name}")).unwrap();
        let start = entry.data_start();
        let length = entry.compressed_size();
        entries.push(serde_json::json!({"path": name, "size": bytes.len(), "sha256": hex(&Sha256::digest(bytes)), "offset": start,
            "compressed_size": length, "method": if name == "data/new.dat" { 8 } else { 0 }}));
        if matches!(name, "game.bin" | "data/new.dat") {
            expected_ranges.push(format!("bytes={start}-{}", start + length - 1));
        }
    }
    let mut manifest = serde_json::to_vec(&serde_json::json!({"schema":1,"archive_size":zip.len(),"archive_sha256":digest,"files":entries})).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let info = ReleaseInfo {
        tag: "v5".into(),
        name: "Fixture".into(),
        published_at: None,
        notes: String::new(),
        asset_name: "game.zip".into(),
        size: zip.len() as u64,
        sha256: Some(digest),
        download_url: format!("{base}/game.zip"),
        manifest: Some(UpdateManifest {
            url: format!("{base}/game.zip.update.json"),
            size: manifest.len() as u64,
            sha256: hex(&Sha256::digest(&manifest)),
        }),
    };
    if matches!(mode, ServerMode::BadManifestBytes) {
        manifest[0] ^= 1;
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    let requests = seen.clone();
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut raw = Vec::new();
            while !raw.ends_with(b"\r\n\r\n") && raw.len() < 8192 {
                match socket.read_u8().await {
                    Ok(byte) => raw.push(byte),
                    Err(_) => break,
                }
            }
            let request = String::from_utf8_lossy(&raw);
            let mut lines = request.lines();
            let url = lines.next().unwrap().split_whitespace().nth(1).unwrap();
            let range = lines.find_map(|line| line.strip_prefix("range: "));
            requests.lock().unwrap().push(range.unwrap_or(url).into());
            let mut status = "200 OK";
            let mut headers = String::new();
            let mut body = if url.ends_with(".update.json") {
                manifest.clone()
            } else {
                zip.clone()
            };
            if let Some(range) = range {
                if !matches!(mode, ServerMode::IgnoreRange) {
                    let (lo, hi) = range
                        .strip_prefix("bytes=")
                        .unwrap()
                        .split_once('-')
                        .unwrap();
                    let lo: usize = lo.parse().unwrap();
                    let hi: usize = hi.parse().unwrap();
                    status = "206 Partial Content";
                    let total =
                        zip.len() + usize::from(matches!(mode, ServerMode::BadContentRange));
                    headers = format!("Content-Range: bytes {lo}-{hi}/{total}\r\n");
                    body = zip[lo..=hi].to_vec();
                    if matches!(mode, ServerMode::BadRangeBytes) && hi - lo > 2 {
                        body[0] ^= 1;
                    }
                }
            } else if url.ends_with(".zip") && matches!(mode, ServerMode::BadArchive) {
                body[0] ^= 1;
            }
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                body.len()
            );
            if socket.write_all(response.as_bytes()).await.is_ok() {
                let _ = socket.write_all(&body).await;
            }
        }
    });
    Scenario {
        info,
        reused,
        blob,
        expected_ranges,
        requests: seen,
        task,
    }
}

fn test_title() -> crate::catalog::Title {
    serde_json::from_value(
        serde_json::json!({"id":"game","name":"Game","repo":"test/game",
        "platforms":{(crate::catalog::PLATFORM): {"asset":"game.zip","executable":"game.bin"}}}),
    )
    .unwrap()
}

fn old_install(root: &Path, reused: &[u8]) -> PathBuf {
    let target = root.join("games/game");
    fs::create_dir_all(target.join("data")).unwrap();
    fs::write(target.join("game.bin"), b"old").unwrap(); // same length, wrong hash
    fs::write(target.join("data/reuse.dat"), reused).unwrap();
    fs::write(target.join("obsolete.txt"), b"only in v1").unwrap();
    target
}

fn verify_tree(target: &Path, s: &Scenario) {
    assert_eq!(fs::read(target.join("game.bin")).unwrap(), b"new");
    assert_eq!(fs::read(target.join("data/reuse.dat")).unwrap(), s.reused);
    assert_eq!(fs::read(target.join("data/new.dat")).unwrap(), s.blob);
    assert_eq!(fs::read(target.join("empty")).unwrap(), b"");
    assert!(!target.join("obsolete.txt").exists());
    assert!(!target.join("wrapper").exists());
}

#[tokio::test]
async fn incrementally_updates_an_arbitrary_base_with_only_changed_ranges() {
    let s = scenario(ServerMode::Normal).await;
    let root = tempfile::tempdir().unwrap();
    let target = old_install(root.path(), &s.reused);
    let stages = Mutex::new(Vec::new());
    let version = install_release(
        &client(),
        root.path(),
        &test_title(),
        s.info.clone(),
        &|p| stages.lock().unwrap().push(p),
    )
    .await
    .unwrap();
    verify_tree(&target, &s);
    assert_eq!(version.version, "v5");
    let mut expected = vec!["/game.zip.update.json".to_owned()];
    expected.extend_from_slice(&s.expected_ranges);
    assert_eq!(*s.requests.lock().unwrap(), expected);
    let stages = stages.into_inner().unwrap();
    assert_eq!(stages[0].stage, "check");
    assert_eq!(stages.last().unwrap().stage, "done");
    assert!(stages.last().unwrap().downloaded < s.info.size);
}

#[tokio::test]
async fn untrusted_sidecar_or_range_retries_with_the_full_archive() {
    for mode in [
        ServerMode::IgnoreRange,
        ServerMode::BadContentRange,
        ServerMode::BadRangeBytes,
        ServerMode::BadManifestBytes,
    ] {
        let s = scenario(mode).await;
        let root = tempfile::tempdir().unwrap();
        let target = old_install(root.path(), &s.reused);
        install_release(
            &client(),
            root.path(),
            &test_title(),
            s.info.clone(),
            &|_| {},
        )
        .await
        .unwrap();
        verify_tree(&target, &s);
        let requests = s.requests.lock().unwrap();
        assert_eq!(requests.first().unwrap(), "/game.zip.update.json");
        assert_eq!(requests.last().unwrap(), "/game.zip");
        assert_eq!(
            requests.len(),
            match mode {
                ServerMode::BadManifestBytes => 2,
                ServerMode::BadRangeBytes => 4,
                _ => 3,
            }
        );
    }
}

#[tokio::test]
async fn no_manifest_or_no_install_uses_the_full_archive() {
    for fresh in [true, false] {
        let s = scenario(ServerMode::Normal).await;
        let root = tempfile::tempdir().unwrap();
        let mut info = s.info.clone();
        if !fresh {
            old_install(root.path(), &s.reused);
            info.manifest = None;
        }
        install_release(&client(), root.path(), &test_title(), info, &|_| {})
            .await
            .unwrap();
        verify_tree(&root.path().join("games/game"), &s);
        assert_eq!(*s.requests.lock().unwrap(), ["/game.zip"]);
    }
}

#[tokio::test]
async fn corrupt_full_fallback_preserves_the_old_install() {
    let s = scenario(ServerMode::BadArchive).await;
    let root = tempfile::tempdir().unwrap();
    let target = old_install(root.path(), &s.reused);
    let mut info = s.info.clone();
    info.manifest.as_mut().unwrap().sha256 = "f".repeat(64);
    let error = install_release(&client(), root.path(), &test_title(), info, &|_| {})
        .await
        .unwrap_err();
    assert!(error.contains("SHA-256 mismatch"), "{error}");
    assert_eq!(fs::read(target.join("game.bin")).unwrap(), b"old");
    assert!(target.join("obsolete.txt").exists());
    assert!(!target.join("data/new.dat").exists());
    assert_eq!(
        *s.requests.lock().unwrap(),
        ["/game.zip.update.json", "/game.zip"]
    );
    assert!(!fs::read_dir(root.path().join("games")).unwrap().any(|e| e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".install-")));
}
