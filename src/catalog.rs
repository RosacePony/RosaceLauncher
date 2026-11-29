//! The catalog lists every title the launcher can install.
//! Source order: ROSACE_CATALOG env var (URL or file path), REMOTE_CATALOG_URL, bundled catalog.json.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Set this to a raw GitHub URL (e.g. a `catalog.json` in a public repo) to add titles
/// without shipping a new launcher. `None` = use the catalog bundled at build time.
pub const REMOTE_CATALOG_URL: Option<&str> = Some("https://raw.githubusercontent.com/RosacePony/RosaceLauncher/main/catalog.json");

const BUNDLED: &str = include_str!("../catalog.json");

pub const PLATFORM: &str = if cfg!(windows) {
    "windows"
} else if cfg!(target_os = "linux") {
    "linux"
} else {
    "macos"
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Catalog {
    pub titles: Vec<Title>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Title {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// GitHub "owner/repo" whose latest release is installed (empty for store titles).
    #[serde(default)]
    pub repo: String,
    /// Banner image: a path inside the launcher (`covers/x.jpg`) or an https URL.
    #[serde(default)]
    pub cover: Option<String>,
    /// Store page (e.g. Steam). Without `repo` the title is store-only (link instead of install);
    /// with `repo` + `platforms` the launcher installs it AND shows a secondary store button.
    /// Launchers up to 0.5.0 treat any `store_url` as store-only: they keep showing the link.
    #[serde(default)]
    pub store_url: Option<String>,
    #[serde(default)]
    pub platforms: HashMap<String, PlatformBuild>,
    /// Sidebar section: "game" (default) or "software".
    #[serde(default = "default_category")]
    pub category: String,
    /// Windows: start the program with administrator rights (UAC prompt), e.g. network tools.
    #[serde(default)]
    pub elevate: bool,
}

pub const CATEGORIES: [&str; 2] = ["game", "software"];

fn default_category() -> String {
    "game".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlatformBuild {
    /// Regex matched against release asset file names.
    pub asset: String,
    /// Path of the program to run, relative to the install folder.
    pub executable: String,
    #[serde(default)]
    pub args: Vec<String>,
}

impl Title {
    pub fn build(&self) -> Option<&PlatformBuild> {
        self.platforms.get(PLATFORM)
    }

    /// Whether the launcher can install this title on this platform (a repo + a build for it).
    pub fn installable(&self) -> bool {
        !self.repo.is_empty() && self.build().is_some()
    }

    /// Only a store link: no repo to install from.
    pub fn store_only(&self) -> bool {
        self.store_url.is_some() && self.repo.is_empty()
    }

    /// Label of the store button ("Steam page" for Steam links).
    pub fn store_label(&self) -> &'static str {
        match &self.store_url {
            Some(u) if u.contains("steampowered.com") || u.contains("steamcommunity.com") => "Steam",
            _ => "Store",
        }
    }
}

pub fn parse(text: &str) -> Result<Catalog, String> {
    let catalog: Catalog = serde_json::from_str(text).map_err(|e| format!("Invalid catalog: {e}"))?;
    for t in &catalog.titles {
        let ok = !t.id.is_empty()
            && t.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if !ok {
            return Err(format!("Invalid title id '{}': use a-z, 0-9, '-' or '_'", t.id));
        }
        if !CATEGORIES.contains(&t.category.as_str()) {
            return Err(format!("Invalid category '{}' for '{}': use {}", t.category, t.id, CATEGORIES.join(" or ")));
        }
        if let Some(url) = &t.store_url {
            if !url.starts_with("https://") {
                return Err(format!("Store link of '{}' must be an https URL", t.id));
            }
            if t.repo.is_empty() {
                continue;
            }
        }
        if t.repo.split('/').count() != 2 {
            return Err(format!("Invalid repo '{}' for '{}': expected owner/name", t.repo, t.id));
        }
        for (platform, build) in &t.platforms {
            regex::Regex::new(&build.asset)
                .map_err(|e| format!("Bad asset regex for {}/{platform}: {e}", t.id))?;
            if build.executable.contains("..") {
                return Err(format!("Executable path of {}/{platform} must stay inside the install folder", t.id));
            }
        }
    }
    Ok(catalog)
}

async fn fetch(client: &reqwest::Client, url: &str) -> Result<Catalog, String> {
    let text = client
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Could not download catalog: {e}"))?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    parse(&text)
}

pub async fn load(client: &reqwest::Client) -> Result<Catalog, String> {
    if let Ok(src) = std::env::var("ROSACE_CATALOG") {
        return if src.starts_with("http://") || src.starts_with("https://") {
            fetch(client, &src).await
        } else {
            parse(&std::fs::read_to_string(&src).map_err(|e| format!("{src}: {e}"))?)
        };
    }
    if let Some(url) = REMOTE_CATALOG_URL {
        if let Ok(c) = fetch(client, url).await {
            return Ok(c);
        }
    }
    parse(BUNDLED)
}

#[cfg(test)]
mod tests {
    #[test]
    fn bundled_catalog_is_valid() {
        super::parse(super::BUNDLED).unwrap();
    }

    #[test]
    fn store_titles_need_no_repo_but_an_https_link() {
        let ok = r#"{"titles":[{"id":"x","name":"x","store_url":"https://store.steampowered.com/app/1/"}]}"#;
        let c = super::parse(ok).unwrap();
        assert!(c.titles[0].build().is_none() && c.titles[0].store_url.is_some());
        let bad = r#"{"titles":[{"id":"x","name":"x","store_url":"javascript:alert(1)"}]}"#;
        assert!(super::parse(bad).is_err());
        let bundled = super::parse(super::BUNDLED).unwrap();
        assert!(bundled.titles.iter().any(|t| t.id == "ponyside" && t.store_url.is_some()));
    }

    #[test]
    fn a_title_can_be_installable_and_on_a_store() {
        let both = r#"{"titles":[{"id":"x","name":"x","repo":"o/x-builds","store_url":"https://store.steampowered.com/app/1/","platforms":{"windows":{"asset":"(?i)windows.*\\.zip$","executable":"x.exe"},"linux":{"asset":"(?i)linux.*\\.tar\\.gz$","executable":"x"},"macos":{"asset":"(?i)mac.*\\.zip$","executable":"x"}}}]}"#;
        let t = &super::parse(both).unwrap().titles[0];
        assert!(t.installable() && !t.store_only());
        assert_eq!(t.store_label(), "Steam");
        let store = &super::parse(r#"{"titles":[{"id":"x","name":"x","store_url":"https://example.itch.io/x"}]}"#).unwrap().titles[0];
        assert!(store.store_only() && !store.installable());
        assert_eq!(store.store_label(), "Store");
        // A repo next to a store link is validated like any installable title.
        assert!(super::parse(r#"{"titles":[{"id":"x","name":"x","repo":"bad","store_url":"https://store.steampowered.com/app/1/"}]}"#).is_err());
        let bad_regex = r#"{"titles":[{"id":"x","name":"x","repo":"o/r","store_url":"https://store.steampowered.com/app/1/","platforms":{"windows":{"asset":"(","executable":"x.exe"}}}]}"#;
        assert!(super::parse(bad_regex).is_err());
    }

    #[test]
    fn categories_default_to_game_and_are_validated() {
        let c = super::parse(r#"{"titles":[{"id":"a","name":"a","repo":"o/r"},{"id":"b","name":"b","repo":"o/r","category":"software","elevate":true}]}"#).unwrap();
        assert_eq!(c.titles[0].category, "game");
        assert!(!c.titles[0].elevate);
        assert_eq!(c.titles[1].category, "software");
        assert!(c.titles[1].elevate);
        assert!(super::parse(r#"{"titles":[{"id":"a","name":"a","repo":"o/r","category":"music"}]}"#).is_err());
    }

    #[test]
    fn bundled_catalog_lists_rosacelan_as_elevated_software() {
        let c = super::parse(super::BUNDLED).unwrap();
        let t = c.titles.iter().find(|t| t.id == "rosacelan").expect("rosacelan entry");
        assert_eq!(t.category, "software");
        assert!(t.elevate);
        assert!(c.titles.iter().filter(|t| t.category == "game").count() >= 2);
    }

    #[test]
    fn bundled_catalog_places_studio_after_rosacelan_with_windows_build() {
        let c = super::parse(super::BUNDLED).unwrap();
        let lan = c.titles.iter().position(|t| t.id == "rosacelan").expect("rosacelan entry");
        assert_eq!(c.titles.iter().filter(|t| t.id == "rosace-studio").count(), 1);
        let studio = &c.titles[lan + 1];
        assert_eq!(studio.id, "rosace-studio");
        assert_eq!(studio.name, "Rosace Studio");
        assert_eq!(studio.category, "software");
        assert!(!studio.elevate);
        assert_eq!(studio.repo, "RosacePony/RosaceStudio-builds");
        assert!(studio.store_url.is_none());
        let windows = studio.platforms.get("windows").expect("Windows build");
        assert_eq!(windows.executable, "studio-app.exe");
        assert!(windows.args.is_empty());
        let asset = regex::Regex::new(&windows.asset).unwrap();
        assert!(asset.is_match("RosaceStudio-windows-x64-v0.1.0.zip"));
        assert!(!asset.is_match("RosaceStudio-linux-x64-v0.1.0.zip"));
        assert!(!asset.is_match("RosaceStudio-windows-x64-v0.1.0.zip.sha256"));
    }

    #[test]
    fn rejects_unsafe_ids() {
        let bad = r#"{"titles":[{"id":"../x","name":"x","repo":"a/b","platforms":{}}]}"#;
        assert!(super::parse(bad).is_err());
    }
}
