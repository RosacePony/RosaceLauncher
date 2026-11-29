//! Patch notes: every GitHub release of a title (`/repos/OWNER/REPO/releases`, paginated),
//! cached on disk (`<data dir>/patchnotes/<id>.json`) with the ETag of the first page, so a
//! refresh costs one conditional request (`If-None-Match` -> 304) and the notes stay readable
//! offline. Release bodies are parsed into a small render model (headings, bullets, paragraphs,
//! bold and links), newest first.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const API: &str = "https://api.github.com";
/// Automatic checks (start-up, 30-minute tick) reuse a cache younger than this;
/// the Refresh button always asks GitHub (still conditional, so usually a cheap 304).
pub const MIN_AGE_SECS: u64 = 10 * 60;
const PER_PAGE: u32 = 100;
/// Safety cap on pagination (1000 releases).
const MAX_PAGES: usize = 10;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Release {
    pub tag: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub prerelease: bool,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// What is stored on disk per title.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cache {
    /// ETag of page 1 of the releases list (sent back as If-None-Match).
    #[serde(default)]
    pub etag: Option<String>,
    /// Unix seconds of the last successful answer (200 or 304).
    #[serde(default)]
    pub fetched_at: u64,
    #[serde(default)]
    pub releases: Vec<Release>,
}

/// Result of a load: the releases plus where they came from.
#[derive(Clone, Debug)]
pub struct Notes {
    pub releases: Vec<Release>,
    pub fetched_at: u64,
    /// Set when GitHub could not be reached: the saved copy is shown instead.
    pub offline: Option<String>,
}

impl Cache {
    fn notes(self, offline: Option<String>) -> Notes {
        Notes { releases: self.releases, fetched_at: self.fetched_at, offline }
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn cache_file(dir: &Path, id: &str) -> PathBuf {
    dir.join("patchnotes").join(format!("{id}.json"))
}

pub fn load_cache(dir: &Path, id: &str) -> Option<Cache> {
    serde_json::from_str(&std::fs::read_to_string(cache_file(dir, id)).ok()?).ok()
}

pub fn save_cache(dir: &Path, id: &str, cache: &Cache) -> Result<(), String> {
    let file = cache_file(dir, id);
    std::fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string(cache).unwrap()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &file).map_err(|e| e.to_string())
}

/// The cache is recent enough to skip the network (clock moved backwards = stale).
pub fn is_fresh(cache: &Cache, now: u64, force: bool) -> bool {
    !force && cache.fetched_at <= now && now - cache.fetched_at < MIN_AGE_SECS
}

/// GitHub's JSON list -> releases, drafts dropped, newest first (ISO dates sort as text).
pub fn parse_releases(json: &str) -> Result<Vec<Release>, String> {
    let list: Vec<GhRelease> = serde_json::from_str(json).map_err(|e| format!("Bad releases list: {e}"))?;
    Ok(list
        .into_iter()
        .filter(|r| !r.draft)
        .map(|r| Release {
            tag: r.tag_name,
            name: r.name.unwrap_or_default(),
            published_at: r.published_at,
            body: r.body.unwrap_or_default(),
            prerelease: r.prerelease,
        })
        .collect())
}

pub fn sort_newest_first(releases: &mut [Release]) {
    // Stable: releases without a date keep GitHub's order, after the dated ones.
    releases.sort_by(|a, b| match (&a.published_at, &b.published_at) {
        (Some(x), Some(y)) => y.cmp(x),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
}

/// The `rel="next"` URL of a GitHub `Link` header.
pub fn next_link(header: &str) -> Option<String> {
    header.split(',').find_map(|part| {
        let (url, params) = part.split_once(';')?;
        params.split(';').any(|p| p.trim() == "rel=\"next\"").then(|| url.trim().trim_start_matches('<').trim_end_matches('>').to_string())
    })
}

enum Fetched {
    NotModified,
    Releases { etag: Option<String>, releases: Vec<Release> },
}

fn http_error(status: u16, remaining: Option<&str>) -> String {
    match status {
        403 | 429 if remaining == Some("0") || status == 429 => "GitHub rate limit reached, try again later".into(),
        403 => "GitHub refused the request (HTTP 403)".into(),
        s => format!("GitHub answered HTTP {s}"),
    }
}

async fn fetch_remote(client: &reqwest::Client, api: &str, repo: &str, etag: Option<&str>) -> Result<Fetched, String> {
    let mut url = format!("{api}/repos/{repo}/releases?per_page={PER_PAGE}");
    let mut releases = Vec::new();
    let mut first_etag = None;
    for page in 0..MAX_PAGES {
        let mut req = client.get(&url).header("Accept", "application/vnd.github+json");
        if page == 0 {
            if let Some(tag) = etag {
                req = req.header("If-None-Match", tag);
            }
        }
        let resp = req.send().await.map_err(|e| format!("Network error: {e}"))?;
        let status = resp.status().as_u16();
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        match status {
            304 if page == 0 => return Ok(Fetched::NotModified),
            // No such (public) repo yet: nothing to show, and nothing to retry soon.
            404 if page == 0 => return Ok(Fetched::Releases { etag: None, releases: Vec::new() }),
            200 => {}
            s => return Err(http_error(s, header("x-ratelimit-remaining").as_deref())),
        }
        if page == 0 {
            first_etag = header("etag");
        }
        let next = header("link").and_then(|l| next_link(&l));
        let text = resp.text().await.map_err(|e| format!("Network error: {e}"))?;
        releases.extend(parse_releases(&text)?);
        match next {
            Some(n) => url = n,
            None => break,
        }
    }
    sort_newest_first(&mut releases);
    Ok(Fetched::Releases { etag: first_etag, releases })
}

/// Releases of `repo` for title `id`: the disk cache when fresh (unless `force`), else GitHub
/// (conditional request); on any network/API failure the saved copy is returned with `offline`.
pub async fn load(client: &reqwest::Client, api: &str, dir: &Path, id: &str, repo: &str, force: bool) -> Result<Notes, String> {
    let cache = load_cache(dir, id);
    let now = now();
    if let Some(c) = cache.as_ref().filter(|c| is_fresh(c, now, force)) {
        return Ok(c.clone().notes(None));
    }
    match fetch_remote(client, api, repo, cache.as_ref().and_then(|c| c.etag.as_deref())).await {
        Ok(Fetched::NotModified) => match cache {
            Some(mut c) => {
                c.fetched_at = now;
                let _ = save_cache(dir, id, &c);
                Ok(c.notes(None))
            }
            None => Err("GitHub answered 304 without a saved copy".into()),
        },
        Ok(Fetched::Releases { etag, releases }) => {
            let c = Cache { etag, fetched_at: now, releases };
            let _ = save_cache(dir, id, &c);
            Ok(c.notes(None))
        }
        Err(e) => match cache {
            Some(c) => Ok(c.notes(Some(e))),
            None => Err(e),
        },
    }
}

// ---- render model ----------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    /// Level 1-6 (`## New`, `## Changes`, `## Fixes`...).
    Heading(u8, Vec<Span>),
    /// Nesting depth 0-3.
    Bullet(u8, Vec<Span>),
    Paragraph(Vec<Span>),
}

/// One release, ready to draw.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub tag: String,
    pub title: String,
    /// YYYY-MM-DD.
    pub date: Option<String>,
    pub prerelease: bool,
    /// The newest non-prerelease (what the launcher installs).
    pub latest: bool,
    pub blocks: Vec<Block>,
}

impl Entry {
    /// The installed build is this release (`v1.2.3` and `1.2.3` match).
    pub fn is_installed(&self, installed: Option<&str>) -> bool {
        installed.is_some_and(|v| v == self.tag || v.trim_start_matches('v') == self.tag.trim_start_matches('v'))
    }
}

pub fn entries(releases: &[Release]) -> Vec<Entry> {
    let mut sorted = releases.to_vec();
    sort_newest_first(&mut sorted);
    let latest = sorted.iter().position(|r| !r.prerelease);
    sorted
        .iter()
        .enumerate()
        .map(|(i, r)| Entry {
            tag: r.tag.clone(),
            title: if r.name.trim().is_empty() { r.tag.clone() } else { r.name.trim().to_string() },
            date: r.published_at.as_deref().and_then(|d| d.get(..10)).map(str::to_string),
            prerelease: r.prerelease,
            latest: Some(i) == latest,
            blocks: parse_markdown(&r.body),
        })
        .collect()
}

/// Every link target in the entries (only these may be opened from the notes).
pub fn links(entries: &[Entry]) -> impl Iterator<Item = &str> {
    entries.iter().flat_map(|e| e.blocks.iter()).flat_map(|b| match b {
        Block::Heading(_, s) | Block::Bullet(_, s) | Block::Paragraph(s) => s.iter(),
    })
    .filter_map(|s| s.link.as_deref())
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("<!--") {
        out.push_str(&rest[..i]);
        rest = rest[i..].find("-->").map(|j| &rest[i + j + 3..]).unwrap_or("");
    }
    out + rest
}

fn bullet_marker(t: &str) -> Option<&str> {
    for m in ["- ", "* ", "+ "] {
        if let Some(r) = t.strip_prefix(m) {
            return Some(r);
        }
    }
    if t == "-" || t == "*" {
        return Some("");
    }
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && digits < 4 {
        let r = &t[digits..];
        if let Some(r) = r.strip_prefix(". ").or_else(|| r.strip_prefix(") ")) {
            return Some(r);
        }
    }
    None
}

fn heading(t: &str) -> Option<(u8, &str)> {
    let level = t.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &t[level..];
    (rest.is_empty() || rest.starts_with(' ')).then(|| (level as u8, rest.trim().trim_end_matches('#').trim()))
}

enum Pending {
    Bullet(u8, String),
    Para(String),
}

/// Markdown subset -> blocks: ATX headings, `-`/`*`/`+`/`1.` bullets (nested by indent, wrapped
/// lines joined), paragraphs, a line that is only `**bold**` becomes a small heading; rules,
/// HTML comments and code fences markers are dropped.
pub fn parse_markdown(body: &str) -> Vec<Block> {
    let body = strip_comments(&body.replace("\r\n", "\n").replace('\r', "\n").replace('\u{feff}', ""));
    let mut blocks = Vec::new();
    let mut pending: Option<Pending> = None;
    let flush = |p: &mut Option<Pending>, blocks: &mut Vec<Block>| match p.take() {
        Some(Pending::Bullet(d, s)) => blocks.push(Block::Bullet(d, inline(&s))),
        Some(Pending::Para(s)) => blocks.push(Block::Paragraph(inline(&s))),
        None => {}
    };
    for raw in body.lines() {
        let line = raw.replace('\t', "    ");
        let t = line.trim();
        if t.is_empty() || t.starts_with("```") || t.starts_with("~~~") {
            flush(&mut pending, &mut blocks);
            continue;
        }
        if t.len() >= 3 && (t.chars().all(|c| c == '-') || t.chars().all(|c| c == '*') || t.chars().all(|c| c == '_') || t.chars().all(|c| c == '=')) {
            flush(&mut pending, &mut blocks);
            continue;
        }
        if let Some((level, text)) = heading(t) {
            flush(&mut pending, &mut blocks);
            if !text.is_empty() {
                blocks.push(Block::Heading(level, inline(text)));
            }
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if let Some(text) = bullet_marker(t) {
            flush(&mut pending, &mut blocks);
            let text = text.strip_prefix("[ ] ").or_else(|| text.strip_prefix("[x] ")).unwrap_or(text);
            pending = Some(Pending::Bullet((indent / 2).min(3) as u8, text.trim().to_string()));
            continue;
        }
        if pending.is_none() && t.len() > 4 && t.starts_with("**") && t.ends_with("**") && !t[2..t.len() - 2].contains("**") && t.len() <= 60 {
            blocks.push(Block::Heading(4, inline(t[2..t.len() - 2].trim().trim_end_matches(':'))));
            continue;
        }
        match &mut pending {
            Some(Pending::Bullet(_, s)) | Some(Pending::Para(s)) => {
                s.push(' ');
                s.push_str(t);
            }
            None => pending = Some(Pending::Para(t.to_string())),
        }
    }
    flush(&mut pending, &mut blocks);
    blocks
}

fn decode_entities(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

fn safe_link(url: &str) -> Option<String> {
    let url = url.trim();
    (url.starts_with("https://") || url.starts_with("http://")).then(|| url.to_string())
}

/// Inline markdown: `**bold**`, `[text](url)`, `<url>`, bare URLs; backticks dropped.
pub fn inline(s: &str) -> Vec<Span> {
    let s = decode_entities(s);
    let mut spans: Vec<Span> = Vec::new();
    let mut bold = false;
    let mut buf = String::new();
    let push = |spans: &mut Vec<Span>, text: String, bold: bool, link: Option<String>| {
        if text.is_empty() {
            return;
        }
        if let Some(last) = spans.last_mut() {
            if last.bold == bold && last.link.is_none() && link.is_none() {
                last.text.push_str(&text);
                return;
            }
        }
        spans.push(Span { text, bold, link });
    };
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if let Some(after) = rest.strip_prefix("**") {
            if bold || after.contains("**") {
                push(&mut spans, std::mem::take(&mut buf), bold, None);
                bold = !bold;
                i += 2;
                continue;
            }
        }
        if rest.starts_with('`') {
            i += 1;
            continue;
        }
        if rest.starts_with('[') {
            if let Some(close) = rest.find("](") {
                if let Some(end) = rest[close + 2..].find(')') {
                    let label = &rest[1..close];
                    let url = &rest[close + 2..close + 2 + end];
                    if !label.contains('[') {
                        if let Some(link) = safe_link(url) {
                            push(&mut spans, std::mem::take(&mut buf), bold, None);
                            push(&mut spans, label.replace("**", "").replace('`', ""), bold, Some(link));
                            i += close + 3 + end;
                            continue;
                        }
                    }
                }
            }
        }
        if rest.starts_with("<http") {
            if let Some(end) = rest.find('>') {
                if let Some(link) = safe_link(&rest[1..end]) {
                    push(&mut spans, std::mem::take(&mut buf), bold, None);
                    push(&mut spans, link.clone(), bold, Some(link));
                    i += end + 1;
                    continue;
                }
            }
        }
        if (rest.starts_with("https://") || rest.starts_with("http://")) && !buf.ends_with('(') {
            let end = rest.find(|c: char| c.is_whitespace() || c == ')' || c == '>').unwrap_or(rest.len());
            let url = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?']);
            push(&mut spans, std::mem::take(&mut buf), bold, None);
            push(&mut spans, url.to_string(), bold, Some(url.to_string()));
            i += url.len();
            continue;
        }
        let c = rest.chars().next().unwrap();
        buf.push(c);
        i += c.len_utf8();
    }
    push(&mut spans, buf, bold, None);
    spans
}

/// Plain text of spans.
#[cfg(test)]
pub fn plain(spans: &[Span]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect()
}

/// What the UI keeps per title.
#[derive(Clone, Debug, Default)]
pub struct TitleNotes {
    pub entries: Vec<Entry>,
    pub fetched_at: u64,
    pub offline: Option<String>,
    pub error: Option<String>,
    pub loading: bool,
}

impl TitleNotes {
    pub fn from_cache(c: Cache) -> Self {
        Self { entries: entries(&c.releases), fetched_at: c.fetched_at, ..Default::default() }
    }

    pub fn from_notes(n: Notes) -> Self {
        Self { entries: entries(&n.releases), fetched_at: n.fetched_at, offline: n.offline, ..Default::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(tag: &str, date: Option<&str>, body: &str) -> Release {
        Release { tag: tag.into(), name: String::new(), published_at: date.map(str::to_string), body: body.into(), prerelease: false }
    }

    #[test]
    fn parses_github_list_drops_drafts_and_sorts_newest_first() {
        let json = r#"[
            {"tag_name":"v0.1.0","name":"A v0.1.0","published_at":"2026-11-20T16:23:50Z","body":"- First","draft":false,"assets":[]},
            {"tag_name":"v0.3.0","name":null,"published_at":null,"body":null,"draft":true},
            {"tag_name":"v0.2.0","name":"","published_at":"2026-11-21T10:00:00Z","body":"x","prerelease":true}
        ]"#;
        let mut r = parse_releases(json).unwrap();
        assert_eq!(r.len(), 2, "draft dropped");
        sort_newest_first(&mut r);
        assert_eq!(r.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(), ["v0.2.0", "v0.1.0"]);
        let e = entries(&r);
        assert_eq!(e[0].title, "v0.2.0", "empty name falls back to the tag");
        assert_eq!(e[1].title, "A v0.1.0");
        assert_eq!(e[1].date.as_deref(), Some("2026-11-20"));
        assert!(e[0].prerelease && !e[0].latest && e[1].latest, "latest = newest non-prerelease");
        assert!(parse_releases("{\"message\":\"x\"}").is_err());
    }

    #[test]
    fn installed_version_is_marked() {
        let e = entries(&[rel("v1.2.0", Some("2026-02-01"), ""), rel("v1.1.0", Some("2026-01-01"), "")]);
        assert!(e[1].is_installed(Some("v1.1.0")));
        assert!(e[1].is_installed(Some("1.1.0")), "with or without the v");
        assert!(!e[0].is_installed(Some("v1.1.0")));
        assert!(!e[0].is_installed(None));
    }

    #[test]
    fn link_header_next_page() {
        let h = r#"<https://api.github.com/repositories/1/releases?per_page=100&page=2>; rel="next", <https://api.github.com/repositories/1/releases?per_page=100&page=3>; rel="last""#;
        assert_eq!(next_link(h).as_deref(), Some("https://api.github.com/repositories/1/releases?per_page=100&page=2"));
        assert_eq!(next_link(r#"<https://x/?page=1>; rel="prev""#), None);
    }

    #[test]
    fn structured_notes_become_sections() {
        let b = parse_markdown("## New\n- New map: **Sunscar** Expanse\n- Kirin\n\n## Changes\n- Faster bots\n  with better paths\n\n## Fixes\n- Fixed the camera\n");
        assert_eq!(b.len(), 7, "{b:?}");
        assert!(matches!(&b[0], Block::Heading(2, s) if plain(s) == "New"));
        let Block::Bullet(0, s) = &b[1] else { panic!("{:?}", b[1]) };
        assert_eq!(s, &vec![
            Span { text: "New map: ".into(), bold: false, link: None },
            Span { text: "Sunscar".into(), bold: true, link: None },
            Span { text: " Expanse".into(), bold: false, link: None },
        ]);
        assert!(matches!(&b[3], Block::Heading(2, s) if plain(s) == "Changes"));
        assert!(matches!(&b[4], Block::Bullet(0, s) if plain(s) == "Faster bots with better paths"), "wrapped line joined");
        assert!(matches!(&b[6], Block::Bullet(0, s) if plain(s) == "Fixed the camera"));
    }

    #[test]
    fn markdown_subset() {
        let b = parse_markdown("\u{feff}Intro line\r\nsecond line.\r\n\r\n**Highlights**\r\n* one\r\n  - nested\r\n1. numbered\r\n---\r\n<!-- hidden -->\r\n### Title ###\r\n```\r\ncode\r\n```");
        assert!(matches!(&b[0], Block::Paragraph(s) if plain(s) == "Intro line second line."), "{b:?}");
        assert!(matches!(&b[1], Block::Heading(4, s) if plain(s) == "Highlights"));
        assert!(matches!(&b[2], Block::Bullet(0, s) if plain(s) == "one"));
        assert!(matches!(&b[3], Block::Bullet(1, s) if plain(s) == "nested"));
        assert!(matches!(&b[4], Block::Bullet(0, s) if plain(s) == "numbered"));
        assert!(matches!(&b[5], Block::Heading(3, s) if plain(s) == "Title"));
        assert!(matches!(&b[6], Block::Paragraph(s) if plain(s) == "code"));
        assert_eq!(b.len(), 7);
        assert!(parse_markdown("").is_empty());
        assert!(matches!(&parse_markdown("#hashtag")[0], Block::Paragraph(_)), "no space: not a heading");
    }

    #[test]
    fn inline_links_bold_and_entities() {
        let s = inline("See [the wiki](https://example.com/w) or <https://a.b/c>, also https://x.y/z. **Bold `code`** &amp; [bad](javascript:alert(1)) **open");
        let found: Vec<_> = s.iter().filter_map(|s| s.link.as_deref()).collect();
        assert_eq!(found, ["https://example.com/w", "https://a.b/c", "https://x.y/z"]);
        assert_eq!(s.iter().find(|s| s.link.as_deref() == Some("https://example.com/w")).unwrap().text, "the wiki");
        assert!(s.iter().any(|s| s.bold && s.text == "Bold code"));
        let text = plain(&s);
        assert!(text.contains(" & [bad](javascript:alert(1)) **open"), "unsafe link and unclosed bold stay literal: {text}");
        let e = entries(&[rel("v1", None, "- [a](https://a.example)")]);
        assert_eq!(links(&e).collect::<Vec<_>>(), ["https://a.example"]);
    }

    #[test]
    fn cache_round_trip_and_freshness() {
        let dir = std::env::temp_dir().join(format!("rl_notes_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(load_cache(&dir, "x").is_none());
        let c = Cache { etag: Some("W/\"abc\"".into()), fetched_at: 1000, releases: vec![rel("v1", Some("2026-01-01T00:00:00Z"), "- a")] };
        save_cache(&dir, "x", &c).unwrap();
        assert_eq!(load_cache(&dir, "x"), Some(c.clone()));
        assert!(is_fresh(&c, 1000 + MIN_AGE_SECS - 1, false));
        assert!(!is_fresh(&c, 1000 + MIN_AGE_SECS, false));
        assert!(!is_fresh(&c, 1001, true), "Refresh always asks");
        assert!(!is_fresh(&c, 10, false), "clock went back");
        let v = TitleNotes::from_cache(c);
        assert_eq!(v.entries.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A tiny HTTP server: page 1 (ETag "v1", Link to page 2), page 2, 304 on a matching
    /// If-None-Match, then 403 rate-limited for `/repos/limited/...`.
    async fn serve() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (b, log) = (base.clone(), seen.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
                let inm = req.lines().find_map(|l| l.to_ascii_lowercase().starts_with("if-none-match:").then(|| l[14..].trim().to_string()));
                log.lock().unwrap().push(format!("{path} {}", inm.clone().unwrap_or_default()));
                let (status, headers, body) = if path.starts_with("/repos/limited/") {
                    ("403 Forbidden", "x-ratelimit-remaining: 0\r\n".to_string(), "{}".to_string())
                } else if path.starts_with("/repos/none/") {
                    ("404 Not Found", String::new(), "{}".to_string())
                } else if path.contains("page=2") {
                    ("200 OK", String::new(), r#"[{"tag_name":"v1.0.0","name":"Old","published_at":"2026-01-01T00:00:00Z","body":"- First"}]"#.to_string())
                } else if inm.as_deref() == Some("\"v1\"") {
                    ("304 Not Modified", "etag: \"v1\"\r\n".to_string(), String::new())
                } else {
                    ("200 OK", format!("etag: \"v1\"\r\nlink: <{b}/repos/o/r/releases?per_page=100&page=2>; rel=\"next\"\r\n"), r###"[{"tag_name":"v1.1.0","name":"New","published_at":"2026-02-01T00:00:00Z","body":"## Fixes\n- Fixed it"}]"###.to_string())
                };
                let resp = format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{headers}\r\n{body}", body.len());
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        (base, seen)
    }

    #[tokio::test]
    async fn fetches_all_pages_then_revalidates_with_etag_and_falls_back_offline() {
        let (api, seen) = serve().await;
        let dir = std::env::temp_dir().join(format!("rl_notes_http_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let client = crate::install::client();

        let n = load(&client, &api, &dir, "t", "o/r", false).await.unwrap();
        assert_eq!(n.releases.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(), ["v1.1.0", "v1.0.0"], "both pages, newest first");
        assert!(n.offline.is_none());
        assert_eq!(load_cache(&dir, "t").unwrap().etag.as_deref(), Some("\"v1\""));
        assert_eq!(seen.lock().unwrap().len(), 2);

        // Fresh cache: no request at all.
        load(&client, &api, &dir, "t", "o/r", false).await.unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);

        // Refresh: one conditional request answered 304, the cached releases are kept.
        let n = load(&client, &api, &dir, "t", "o/r", true).await.unwrap();
        assert_eq!(n.releases.len(), 2);
        assert!(seen.lock().unwrap().last().unwrap().ends_with("\"v1\""), "If-None-Match sent: {:?}", seen.lock().unwrap());
        assert_eq!(seen.lock().unwrap().len(), 3);

        // Rate limited with a saved copy: offline fallback; without one: an error.
        let c = load_cache(&dir, "t").unwrap();
        save_cache(&dir, "lim", &Cache { fetched_at: 0, ..c }).unwrap();
        let n = load(&client, &api, &dir, "lim", "limited/r", false).await.unwrap();
        assert_eq!(n.releases.len(), 2);
        assert!(n.offline.as_deref().unwrap().contains("rate limit"), "{:?}", n.offline);
        assert!(load(&client, &api, &dir, "lim2", "limited/r", true).await.unwrap_err().contains("rate limit"));

        // A repo without releases (404): empty list, cached.
        assert!(load(&client, &api, &dir, "none", "none/r", true).await.unwrap().releases.is_empty());

        // Network down: the saved copy.
        let n = load(&client, "http://127.0.0.1:9", &dir, "t", "o/r", true).await.unwrap();
        assert!(n.offline.is_some() && n.releases.len() == 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[ignore = "network: real GitHub API"]
    async fn loads_real_builds_repo_releases() {
        let dir = std::env::temp_dir().join(format!("rl_notes_live_{}", std::process::id()));
        let n = load(&crate::install::client(), API, &dir, "claws-and-magic", "RosacePony/ClawsAndMagic-builds", true).await.unwrap();
        assert!(n.offline.is_none() && n.releases.len() > 30, "{} releases {:?}", n.releases.len(), n.offline);
        let e = entries(&n.releases);
        assert!(e[0].latest && e.iter().all(|e| e.date.is_some()));
        println!("{} releases, newest {} ({:?}), {} blocks", e.len(), e[0].title, e[0].date, e[0].blocks.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_release_bodies_render() {
        // Older Studio-style prose and Claws & Magic bullets both give readable blocks.
        let b = parse_markdown("Rosace Studio v0.1.10 removes buttons.\r\n\r\n- File menu Save, Save As and Import, Ctrl+S / Ctrl+I remain.\r\n- Playback remains.");
        assert_eq!(b.len(), 3);
        let b = parse_markdown("- Fixed: your companion could appear with another character's look");
        assert!(matches!(&b[0], Block::Bullet(0, s) if plain(s).starts_with("Fixed: your")));
    }
}
