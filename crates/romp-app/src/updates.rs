//! Whether a newer Rompagnons is out, and which of its downloads suits this computer.
use crate::external::Asset;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const RELEASES: &str = "https://api.github.com/repos/RompEmu/RomP/releases/latest";
/// Hucflix pre-releases live on Noah's fork. The list endpoint, since `latest` skips pre-releases.
pub const HUCFLIX_RELEASES: &str = "https://api.github.com/repos/Noah-81/Rompagnons/releases";
/// The Ed25519 public key Hucflix signs each published update file with, as raw 32 bytes
/// (base64 `WobzfJCZ1ONoTuAAC+zZb4wzFX7BeOmD4bplF39NIhg=`). The private key never leaves
/// Noah's machines; a stolen GitHub account cannot produce a valid `.sig` with it.
pub const HUCFLIX_ED25519_PUBLIC_KEY: [u8; 32] = [
    0x5a, 0x86, 0xf3, 0x7c, 0x90, 0x99, 0xd4, 0xe3, 0x68, 0x4e, 0xe0, 0x00, 0x0b, 0xec, 0xd9, 0x6f,
    0x8c, 0x33, 0x15, 0x7e, 0xc1, 0x78, 0xe9, 0x83, 0xe1, 0xba, 0x65, 0x17, 0x7f, 0x4d, 0x22, 0x18,
];
pub const STATE_KEY: &str = "updates";
const CHECK_EVERY: i64 = 24 * 60 * 60;

/// This build's Hucflix number, fixed at compile time by `HUCFLIX_BUILD`. `None` on an upstream
/// build, which then only ever updates from RompEmu/RomP.
pub fn hucflix_build() -> Option<u64> {
    option_env!("HUCFLIX_BUILD").and_then(|v| v.parse().ok())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Windows,
    AppImage,
    Deb,
    Rpm,
    Linux,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else if running_appimage().is_some() {
            Self::AppImage
        } else {
            let marker = std::env::current_exe()
                .ok()
                .and_then(|exe| std::fs::read_to_string(exe.with_file_name("package")).ok());
            Self::installed_by(marker.as_deref()).unwrap_or(Self::Linux)
        }
    }

    /// The .deb and .rpm put a file named `package` beside the program, saying which they are.
    fn installed_by(marker: Option<&str>) -> Option<Self> {
        match marker?.trim() {
            "deb" => Some(Self::Deb),
            "rpm" => Some(Self::Rpm),
            _ => None,
        }
    }

    fn asset_name(self, version: &str) -> String {
        match self {
            Self::MacOs => format!("RomP-{version}-macos-arm64.zip"),
            Self::Windows => format!("RomP-{version}-windows-x86_64.zip"),
            Self::AppImage => format!("RomP-{version}-x86_64.AppImage"),
            Self::Deb => format!("RomP-{version}-x86_64.deb"),
            Self::Rpm => format!("RomP-{version}-x86_64.rpm"),
            Self::Linux => format!("RomP-{version}-linux-x86_64.tar.gz"),
        }
    }

    /// The Hucflix pre-release assets for this platform, best name first: Rompagnons-* since
    /// the rename, RomP-* as published before it, which installs V9 to V11 still look for.
    /// Only Windows and AppImage are published.
    fn hucflix_assets(self) -> &'static [&'static str] {
        match self {
            Self::Windows => &[
                "Rompagnons-nightly-windows-x86_64.zip",
                "RomP-nightly-windows-x86_64.zip",
            ],
            Self::AppImage => &[
                "Rompagnons-nightly-x86_64.AppImage",
                "RomP-nightly-x86_64.AppImage",
            ],
            _ => &[],
        }
    }
}

/// The AppImage this program runs from. `APPIMAGE` alone isn't enough: programs started
/// from inside another AppImage, such as a terminal in an editor, inherit it.
pub fn running_appimage() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let image = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let dir = std::env::var_os("APPDIR").map(PathBuf::from);
    appimage_of(&exe, image.as_deref(), dir.as_deref())
}

fn appimage_of(exe: &Path, image: Option<&Path>, dir: Option<&Path>) -> Option<PathBuf> {
    let dir = dir?;
    let name = dir.file_name()?.to_string_lossy();
    let unpacked = name.starts_with(".mount_") || name.starts_with("appimage_extracted_");
    (unpacked && exe.starts_with(dir)).then(|| image.map(Path::to_path_buf))?
}

/// The newest release, with the download for this computer when it has one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub page: String,
    pub download: Option<String>,
    #[serde(default)]
    pub file: Option<String>,
    /// `sha256:<hex>`, as GitHub recorded it for `file`.
    #[serde(default)]
    pub digest: Option<String>,
    /// The `.sha512` file published beside a Hucflix download, holding its SHA-512.
    #[serde(default)]
    pub sha512_url: Option<String>,
    /// The `.sig` file published beside a Hucflix download, holding the 64 raw bytes of its
    /// Ed25519 signature.
    #[serde(default)]
    pub sig_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub checked_at: i64,
    pub latest: Option<Release>,
    pub skipped: Option<String>,
}

impl Release {
    /// Whether Rompagnons can update itself to this release: it has a file for this computer and
    /// a checksum of it, GitHub's or a `.sha512` file published beside it. A Hucflix release
    /// also needs its `.sig`, so a stolen GitHub account alone can't push a build.
    pub fn installable(&self) -> bool {
        self.download.is_some()
            && self.file.is_some()
            && (self
                .digest
                .as_deref()
                .is_some_and(|d| d.starts_with("sha256:"))
                || (self.sha512_url.is_some() && self.sig_url.is_some()))
    }

    /// How to name this release to the person: `Hucflix 12` for a Hucflix pre-release.
    pub fn display(&self) -> String {
        hucflix_tag(&self.version)
            .map(|n| format!("Hucflix {n}"))
            .unwrap_or_else(|| self.version.clone())
    }
}

impl State {
    pub fn from_json(text: Option<&str>) -> Self {
        text.and_then(|t| serde_json::from_str(t).ok())
            .unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("update state serializes")
    }

    pub fn due(&self, now: i64) -> bool {
        now < self.checked_at || now - self.checked_at >= CHECK_EVERY
    }

    /// The newest release, when it's newer than this one.
    pub fn available(&self, current: &str) -> Option<&Release> {
        self.latest
            .as_ref()
            .filter(|latest| newer(&latest.version, current))
    }

    /// The release to tell about: newer than this one, and not skipped.
    pub fn offer(&self, current: &str) -> Option<&Release> {
        self.available(current)
            .filter(|latest| self.skipped.as_deref() != Some(&latest.version))
    }
}

/// `0.13.1` or `v0.13.1`. Pre-releases and anything else give `None`.
fn version(tag: &str) -> Option<(u64, u64, u64)> {
    let mut parts = tag.strip_prefix('v').unwrap_or(tag).split('.');
    let mut next = || parts.next()?.parse().ok();
    let found = (next()?, next()?, next()?);
    parts.next().is_none().then_some(found)
}

/// `hucflix-test-12` gives 12; anything else, including upstream version tags, gives `None`.
fn hucflix_tag(tag: &str) -> Option<u64> {
    let digits = tag.strip_prefix("hucflix-test-")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn newer(candidate: &str, current: &str) -> bool {
    // A Hucflix build only ever accepts a Hucflix tag, an upstream build only a version.
    match (hucflix_tag(candidate), hucflix_tag(current)) {
        (Some(a), Some(b)) => a > b,
        _ => matches!((version(candidate), version(current)), (Some(a), Some(b)) if a > b),
    }
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    assets: Vec<Asset>,
}

fn release_from(found: GitHubRelease, platform: Platform) -> Option<Release> {
    let (major, minor, patch) = version(&found.tag_name)?;
    let version = format!("{major}.{minor}.{patch}");
    let file = platform.asset_name(&version);
    let asset = found.assets.into_iter().find(|a| a.name == file);
    Some(Release {
        version,
        page: found.html_url,
        download: asset.as_ref().map(|a| a.browser_download_url.clone()),
        file: asset.as_ref().map(|a| a.name.clone()),
        digest: asset.and_then(|a| a.digest),
        sha512_url: None,
        sig_url: None,
    })
}

pub async fn latest(
    http: &reqwest::Client,
    url: &str,
    platform: Platform,
) -> Result<Release, String> {
    let found: GitHubRelease = http
        .get(url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let tag = found.tag_name.clone();
    release_from(found, platform).ok_or_else(|| format!("{tag} isn't a version"))
}

/// The `hucflix-test-N` releases above `build`, greatest number first; other tags don't count.
fn hucflix_releases_above<'a>(releases: &'a [GitHubRelease], build: u64) -> Vec<&'a GitHubRelease> {
    let mut found: Vec<&GitHubRelease> = releases
        .iter()
        .filter(|r| hucflix_tag(&r.tag_name).is_some_and(|n| n > build))
        .collect();
    found.sort_by_key(|r| std::cmp::Reverse(hucflix_tag(&r.tag_name).unwrap_or(0)));
    found
}

/// The release to install from the candidates, greatest Hucflix number first: the first
/// with a complete set for this platform (file + .sha512 + .sig), so an incomplete newer
/// pre-release cannot mask an installable older one. When none is complete, the newest,
/// only to link its page.
fn pick_hucflix(candidates: &[&GitHubRelease], platform: Platform) -> Release {
    candidates
        .iter()
        .map(|r| hucflix_release(r, platform))
        .find(|r| r.installable())
        .unwrap_or_else(|| hucflix_release(candidates[0], platform))
}

fn hucflix_release(found: &GitHubRelease, platform: Platform) -> Release {
    let asset_of = |name: &str| found.assets.iter().find(|a| a.name == name);
    let beside = |name: &str, suffix: &str| asset_of(&format!("{name}{suffix}"));
    // The first name with a complete set (file + .sha512 + .sig) wins, so an incomplete
    // Rompagnons-* asset can't mask a complete RomP-* one. Without any complete set, the
    // first name with just the file is kept, and `installable` then refuses it.
    let names = platform.hucflix_assets();
    let complete = names
        .iter()
        .find(|name| {
            asset_of(name).is_some()
                && beside(name, ".sha512").is_some()
                && beside(name, ".sig").is_some()
        })
        .or_else(|| names.iter().find(|name| asset_of(name).is_some()));
    let asset = complete.and_then(|name| asset_of(name));
    let checksum = complete.and_then(|name| beside(name, ".sha512"));
    let signature = complete.and_then(|name| beside(name, ".sig"));
    Release {
        version: found.tag_name.clone(),
        page: found.html_url.clone(),
        download: asset.map(|a| a.browser_download_url.clone()),
        file: asset.map(|a| a.name.clone()),
        digest: None,
        sha512_url: checksum.map(|a| a.browser_download_url.clone()),
        sig_url: signature.map(|a| a.browser_download_url.clone()),
    }
}

/// The newest Hucflix pre-release after this build's number, with this computer's download when
/// the release has one. Never an upstream RomP release.
pub async fn latest_hucflix(
    http: &reqwest::Client,
    url: &str,
    build: u64,
    platform: Platform,
) -> Result<Release, String> {
    let found: Vec<GitHubRelease> = http
        .get(url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let candidates = hucflix_releases_above(&found, build);
    if candidates.is_empty() {
        return Err(format!("no Hucflix release after hucflix-test-{build}"));
    }
    Ok(pick_hucflix(&candidates, platform))
}

/// This build's version, as shown to the person: `Hucflix 9` on a Hucflix build.
/// Development builds can pretend to be another, to try the update check.
pub fn current_version() -> String {
    if let Some(build) = hucflix_build() {
        return format!("Hucflix {build}");
    }
    #[cfg(debug_assertions)]
    if let Ok(pretend) = std::env::var("ROMP_PRETEND_VERSION") {
        return pretend;
    }
    env!("CARGO_PKG_VERSION").to_string()
}

/// This build's name on its own update channel, for comparing with a release's tag: the
/// Hucflix tag on a Hucflix build, the plain version upstream.
pub fn current_tag() -> String {
    match hucflix_build() {
        Some(build) => format!("hucflix-test-{build}"),
        None => current_version(),
    }
}

/// Whether Homebrew installed Rompagnons, which then updates it with `brew upgrade`.
pub fn homebrew() -> bool {
    cfg!(target_os = "macos")
        && ["/opt/homebrew/Caskroom/romp", "/usr/local/Caskroom/romp"]
            .iter()
            .any(|dir| std::path::Path::new(dir).is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 24 * 60 * 60;

    fn github(tag: &str, names: &[&str]) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag.into(),
            html_url: format!("https://github.com/RompEmu/RomP/releases/tag/{tag}"),
            assets: names
                .iter()
                .map(|name| Asset {
                    name: (*name).into(),
                    browser_download_url: format!("https://example.com/{name}"),
                    digest: None,
                })
                .collect(),
        }
    }

    const ALL_FILES: [&str; 12] = [
        "RomP-0.13.1-linux-x86_64.tar.gz",
        "RomP-0.13.1-linux-x86_64.tar.gz.sha512",
        "RomP-0.13.1-macos-arm64.zip",
        "RomP-0.13.1-macos-arm64.zip.sha512",
        "RomP-0.13.1-windows-x86_64.zip",
        "RomP-0.13.1-windows-x86_64.zip.sha512",
        "RomP-0.13.1-x86_64.AppImage",
        "RomP-0.13.1-x86_64.AppImage.sha512",
        "RomP-0.13.1-x86_64.deb",
        "RomP-0.13.1-x86_64.deb.sha512",
        "RomP-0.13.1-x86_64.rpm",
        "RomP-0.13.1-x86_64.rpm.sha512",
    ];

    fn release(version: &str) -> Release {
        Release {
            version: version.into(),
            page: format!("https://github.com/RompEmu/RomP/releases/tag/v{version}"),
            download: None,
            file: None,
            digest: None,
            sha512_url: None,
            sig_url: None,
        }
    }

    #[test]
    fn versions_parse_with_or_without_a_v() {
        assert_eq!(version("v0.13.1"), Some((0, 13, 1)));
        assert_eq!(version("0.13.1"), Some((0, 13, 1)));
        assert_eq!(version("v1.0.0-beta.1"), None);
        assert_eq!(version("v1.0"), None);
        assert_eq!(version("nightly"), None);
    }

    #[test]
    fn versions_compare_by_number_not_text() {
        assert!(newer("0.13.10", "0.13.9"));
        assert!(newer("v0.14.0", "0.13.1"));
        assert!(newer("1.0.0", "0.99.99"));
        assert!(!newer("0.13.1", "0.13.1"));
        assert!(!newer("0.13.0", "0.13.1"));
        assert!(!newer("garbage", "0.13.1"));
    }

    #[test]
    fn each_platform_gets_its_own_download() {
        let pick = |platform| {
            release_from(github("v0.13.1", &ALL_FILES), platform)
                .unwrap()
                .download
                .unwrap()
        };
        assert!(pick(Platform::MacOs).ends_with("/RomP-0.13.1-macos-arm64.zip"));
        assert!(pick(Platform::Windows).ends_with("/RomP-0.13.1-windows-x86_64.zip"));
        assert!(pick(Platform::AppImage).ends_with("/RomP-0.13.1-x86_64.AppImage"));
        assert!(pick(Platform::Linux).ends_with("/RomP-0.13.1-linux-x86_64.tar.gz"));
        assert!(pick(Platform::Deb).ends_with("/RomP-0.13.1-x86_64.deb"));
        assert!(pick(Platform::Rpm).ends_with("/RomP-0.13.1-x86_64.rpm"));
    }

    #[test]
    fn a_release_names_its_file_and_githubs_checksum() {
        let mut found = github("v0.13.1", &ALL_FILES);
        for asset in &mut found.assets {
            asset.digest = Some(format!("sha256:{}", asset.name.len()));
        }
        let release = release_from(found, Platform::Windows).unwrap();
        assert_eq!(
            release.file.as_deref(),
            Some("RomP-0.13.1-windows-x86_64.zip")
        );
        assert_eq!(release.digest.as_deref(), Some("sha256:30"));
        assert_eq!(release.sha512_url, None);
    }

    #[test]
    fn a_release_saved_before_files_were_kept_still_loads() {
        let saved = r#"{"checked_at":1,"latest":{"version":"0.14.0","page":"p","download":"d"}}"#;
        let state = State::from_json(Some(saved));
        let latest = state.latest.unwrap();
        assert_eq!(latest.download.as_deref(), Some("d"));
        assert_eq!(latest.file, None);
        assert_eq!(latest.digest, None);
    }

    #[test]
    fn only_a_release_with_its_file_and_checksum_installs() {
        let mut found = release("0.31.0");
        assert!(!found.installable());
        found.download = Some("https://example.com/RomP.zip".into());
        found.file = Some("RomP.zip".into());
        assert!(!found.installable());
        found.digest = Some("sha256:ab".into());
        assert!(found.installable());
        found.digest = Some("md5:ab".into());
        assert!(!found.installable());
    }

    #[test]
    fn an_appimage_is_ours_only_when_this_program_runs_from_it() {
        let image = Path::new("/home/a/RomP.AppImage");
        let mounted = Path::new("/tmp/.mount_RomPab12");
        assert_eq!(
            appimage_of(
                Path::new("/tmp/.mount_RomPab12/usr/bin/romp"),
                Some(image),
                Some(mounted)
            ),
            Some(image.to_path_buf())
        );
        assert_eq!(
            appimage_of(
                Path::new("/tmp/appimage_extracted_9f/usr/bin/romp"),
                Some(image),
                Some(Path::new("/tmp/appimage_extracted_9f"))
            ),
            Some(image.to_path_buf())
        );
        // Started from a terminal inside another AppImage, which passed its variables on.
        assert_eq!(
            appimage_of(
                Path::new("/home/a/RomP/romp"),
                Some(Path::new("/home/a/Editor.AppImage")),
                Some(Path::new("/tmp/.mount_Editor1"))
            ),
            None
        );
        assert_eq!(
            appimage_of(
                Path::new("/opt/x/usr/bin/romp"),
                Some(image),
                Some(Path::new("/opt/x"))
            ),
            None
        );
        assert_eq!(appimage_of(Path::new("/usr/bin/romp"), None, None), None);
    }

    #[test]
    fn a_package_says_which_kind_it_is() {
        assert_eq!(Platform::installed_by(Some("deb\n")), Some(Platform::Deb));
        assert_eq!(Platform::installed_by(Some("rpm\n")), Some(Platform::Rpm));
        assert_eq!(Platform::installed_by(Some("snap\n")), None);
        assert_eq!(Platform::installed_by(None), None);
    }

    #[test]
    fn a_release_without_this_computers_file_still_links_its_page() {
        let found = release_from(github("v0.14.0", &[]), Platform::MacOs).unwrap();
        assert_eq!(found.version, "0.14.0");
        assert_eq!(
            found.page,
            "https://github.com/RompEmu/RomP/releases/tag/v0.14.0"
        );
        assert_eq!(found.download, None);
    }

    #[test]
    fn a_tag_that_isnt_a_version_is_no_release() {
        assert_eq!(
            release_from(github("nightly", &ALL_FILES), Platform::Linux),
            None
        );
    }

    #[test]
    fn checks_at_most_once_a_day() {
        let state = State {
            checked_at: 1_000_000,
            ..State::default()
        };
        assert!(State::default().due(1_000_000));
        assert!(!state.due(1_000_000 + DAY - 1));
        assert!(state.due(1_000_000 + DAY));
        assert!(state.due(1_000_000 - 1), "a clock set back checks again");
    }

    #[test]
    fn offers_only_a_newer_release_that_wasnt_skipped() {
        let mut state = State {
            latest: Some(release("0.14.0")),
            ..State::default()
        };
        assert_eq!(state.offer("0.13.1"), Some(&release("0.14.0")));
        assert_eq!(state.offer("0.14.0"), None);
        assert_eq!(state.offer("0.15.0"), None);
        state.skipped = Some("0.14.0".into());
        assert_eq!(state.offer("0.13.1"), None);
        assert_eq!(state.available("0.13.1"), Some(&release("0.14.0")));
        assert_eq!(state.available("0.14.0"), None);
        state.latest = Some(release("0.14.1"));
        assert_eq!(state.offer("0.13.1"), Some(&release("0.14.1")));
    }

    #[test]
    fn state_round_trips_and_bad_json_starts_over() {
        let state = State {
            checked_at: 42,
            latest: Some(release("0.14.0")),
            skipped: Some("0.13.9".into()),
        };
        assert_eq!(State::from_json(Some(&state.to_json())), state);
        assert_eq!(State::from_json(Some("{oops")), State::default());
        assert_eq!(State::from_json(None), State::default());
    }

    #[test]
    fn this_build_reports_its_own_version() {
        assert_eq!(current_version(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn without_hucflix_build_the_upstream_channel_stays() {
        // The test build is compiled without HUCFLIX_BUILD, like an upstream release.
        assert_eq!(hucflix_build(), None);
        assert_eq!(current_tag(), env!("CARGO_PKG_VERSION"));
        assert!(!newer("hucflix-test-99", env!("CARGO_PKG_VERSION")));
        assert!(!newer("0.99.0", "hucflix-test-9"));
    }

    #[test]
    fn hucflix_tags_parse_their_number_only() {
        assert_eq!(hucflix_tag("hucflix-test-8"), Some(8));
        assert_eq!(hucflix_tag("hucflix-test-12"), Some(12));
        assert_eq!(hucflix_tag("hucflix-test-"), None);
        assert_eq!(hucflix_tag("hucflix-test-8rc1"), None);
        assert_eq!(hucflix_tag("hucflix-test-+8"), None);
        assert_eq!(hucflix_tag("v0.13.1"), None);
        assert_eq!(hucflix_tag("nightly"), None);
    }

    #[test]
    fn hucflix_tags_compare_by_number() {
        assert!(newer("hucflix-test-9", "hucflix-test-8"));
        assert!(newer("hucflix-test-10", "hucflix-test-9"));
        assert!(!newer("hucflix-test-8", "hucflix-test-8"));
        assert!(!newer("hucflix-test-7", "hucflix-test-8"));
    }

    const HUCFLIX_FILES: [&str; 6] = [
        "RomP-nightly-windows-x86_64.zip",
        "RomP-nightly-windows-x86_64.zip.sha512",
        "RomP-nightly-windows-x86_64.zip.sig",
        "RomP-nightly-x86_64.AppImage",
        "RomP-nightly-x86_64.AppImage.sha512",
        "RomP-nightly-x86_64.AppImage.sig",
    ];

    const BOTH_SETS: [&str; 12] = [
        "Rompagnons-nightly-windows-x86_64.zip",
        "Rompagnons-nightly-windows-x86_64.zip.sha512",
        "Rompagnons-nightly-windows-x86_64.zip.sig",
        "Rompagnons-nightly-x86_64.AppImage",
        "Rompagnons-nightly-x86_64.AppImage.sha512",
        "Rompagnons-nightly-x86_64.AppImage.sig",
        "RomP-nightly-windows-x86_64.zip",
        "RomP-nightly-windows-x86_64.zip.sha512",
        "RomP-nightly-windows-x86_64.zip.sig",
        "RomP-nightly-x86_64.AppImage",
        "RomP-nightly-x86_64.AppImage.sha512",
        "RomP-nightly-x86_64.AppImage.sig",
    ];

    #[test]
    fn the_greatest_hucflix_tag_above_the_build_comes_first() {
        let releases = vec![
            github("v0.14.0", &HUCFLIX_FILES),
            github("hucflix-test-8", &HUCFLIX_FILES),
            github("nightly", &HUCFLIX_FILES),
            github("hucflix-test-11", &HUCFLIX_FILES),
            github("hucflix-test-9", &HUCFLIX_FILES),
        ];
        let above: Vec<&str> = hucflix_releases_above(&releases, 8)
            .iter()
            .map(|r| r.tag_name.as_str())
            .collect();
        assert_eq!(above, ["hucflix-test-11", "hucflix-test-9"]);
        // Equal or lower numbers, and tags that aren't Hucflix, are ignored.
        assert!(hucflix_releases_above(&releases, 11).is_empty());
        assert!(hucflix_releases_above(&releases, 12).is_empty());
        assert!(hucflix_releases_above(&[github("v0.14.0", &HUCFLIX_FILES)], 0).is_empty());
    }

    #[test]
    fn an_incomplete_newer_prerelease_does_not_mask_an_installable_older_one() {
        // hucflix-test-11 has the Windows ZIP but no .sig; hucflix-test-10 is complete.
        let incomplete = github(
            "hucflix-test-11",
            &[
                "Rompagnons-nightly-windows-x86_64.zip",
                "Rompagnons-nightly-windows-x86_64.zip.sha512",
            ],
        );
        let complete = github("hucflix-test-10", &BOTH_SETS);
        let candidates = [&incomplete, &complete];
        let release = pick_hucflix(&candidates, Platform::Windows);
        assert_eq!(release.version, "hucflix-test-10");
        assert_eq!(
            release.file.as_deref(),
            Some("Rompagnons-nightly-windows-x86_64.zip")
        );
        assert!(release.installable());
        // Both complete: the newest wins.
        let newer = github("hucflix-test-11", &BOTH_SETS);
        let release = pick_hucflix(&[&newer, &complete], Platform::Windows);
        assert_eq!(release.version, "hucflix-test-11");
        assert!(release.installable());
        // None complete for this platform: the newest is returned, just to link its page.
        let release = pick_hucflix(&candidates, Platform::MacOs);
        assert_eq!(release.version, "hucflix-test-11");
        assert!(!release.installable());
    }

    #[test]
    fn a_hucflix_release_takes_its_platforms_asset_and_sha512_file() {
        let found = github("hucflix-test-9", &HUCFLIX_FILES);
        let release = hucflix_release(&found, Platform::Windows);
        assert_eq!(release.version, "hucflix-test-9");
        assert_eq!(release.display(), "Hucflix 9");
        assert_eq!(
            release.file.as_deref(),
            Some("RomP-nightly-windows-x86_64.zip")
        );
        assert!(release
            .download
            .as_deref()
            .is_some_and(|u| u.ends_with("/RomP-nightly-windows-x86_64.zip")));
        assert!(release
            .sha512_url
            .as_deref()
            .is_some_and(|u| u.ends_with("/RomP-nightly-windows-x86_64.zip.sha512")));
        assert!(release
            .sig_url
            .as_deref()
            .is_some_and(|u| u.ends_with("/RomP-nightly-windows-x86_64.zip.sig")));
        assert!(release.installable());
        let image = hucflix_release(&found, Platform::AppImage);
        assert_eq!(image.file.as_deref(), Some("RomP-nightly-x86_64.AppImage"));
        assert!(image.installable());
    }

    #[test]
    fn a_hucflix_release_prefers_the_rompagnons_names_when_both_sets_are_complete() {
        let found = github("hucflix-test-9", &BOTH_SETS);
        let release = hucflix_release(&found, Platform::Windows);
        assert_eq!(
            release.file.as_deref(),
            Some("Rompagnons-nightly-windows-x86_64.zip")
        );
        assert!(release
            .sha512_url
            .as_deref()
            .is_some_and(|u| u.ends_with("/Rompagnons-nightly-windows-x86_64.zip.sha512")));
        assert!(release
            .sig_url
            .as_deref()
            .is_some_and(|u| u.ends_with("/Rompagnons-nightly-windows-x86_64.zip.sig")));
        assert!(release.installable());
        let image = hucflix_release(&found, Platform::AppImage);
        assert_eq!(
            image.file.as_deref(),
            Some("Rompagnons-nightly-x86_64.AppImage")
        );
        assert!(image.installable());
    }

    #[test]
    fn an_incomplete_rompagnons_set_does_not_mask_a_complete_romp_set() {
        // Rompagnons-* is there but its .sig is missing; the complete RomP-* set wins.
        let found = github(
            "hucflix-test-9",
            &[
                "Rompagnons-nightly-windows-x86_64.zip",
                "Rompagnons-nightly-windows-x86_64.zip.sha512",
                "RomP-nightly-windows-x86_64.zip",
                "RomP-nightly-windows-x86_64.zip.sha512",
                "RomP-nightly-windows-x86_64.zip.sig",
            ],
        );
        let release = hucflix_release(&found, Platform::Windows);
        assert_eq!(
            release.file.as_deref(),
            Some("RomP-nightly-windows-x86_64.zip")
        );
        assert!(release.installable());
    }

    #[test]
    fn with_no_complete_set_the_first_file_found_is_kept_but_not_installable() {
        // Only an incomplete Rompagnons-* set: named, downloadable, but refused at install.
        let found = github("hucflix-test-9", &["Rompagnons-nightly-windows-x86_64.zip"]);
        let release = hucflix_release(&found, Platform::Windows);
        assert_eq!(
            release.file.as_deref(),
            Some("Rompagnons-nightly-windows-x86_64.zip")
        );
        assert!(release.download.is_some());
        assert!(!release.installable());
    }

    #[test]
    fn a_hucflix_release_without_this_platforms_asset_only_links_its_page() {
        let found = github("hucflix-test-9", &HUCFLIX_FILES);
        let release = hucflix_release(&found, Platform::MacOs);
        assert_eq!(release.download, None);
        assert_eq!(release.file, None);
        assert_eq!(release.sha512_url, None);
        assert_eq!(release.sig_url, None);
        assert!(!release.installable());
        assert_eq!(
            release.page,
            "https://github.com/RompEmu/RomP/releases/tag/hucflix-test-9"
        );
        // The asset there but its .sha512 or .sig missing is not installable either.
        let only_asset = github("hucflix-test-9", &["RomP-nightly-windows-x86_64.zip"]);
        let release = hucflix_release(&only_asset, Platform::Windows);
        assert!(release.download.is_some());
        assert!(!release.installable());
        let no_sig = github(
            "hucflix-test-9",
            &[
                "RomP-nightly-windows-x86_64.zip",
                "RomP-nightly-windows-x86_64.zip.sha512",
            ],
        );
        let release = hucflix_release(&no_sig, Platform::Windows);
        assert!(release.sha512_url.is_some());
        assert_eq!(release.sig_url, None);
        assert!(!release.installable());
    }

    #[test]
    fn a_hucflix_release_saved_in_the_state_still_loads() {
        let saved = r#"{"checked_at":1,"latest":{"version":"hucflix-test-9","page":"p","download":"d","file":"f","sha512_url":"s","sig_url":"g"}}"#;
        let state = State::from_json(Some(saved));
        let latest = state.latest.clone().unwrap();
        assert_eq!(latest.display(), "Hucflix 9");
        assert_eq!(latest.sha512_url.as_deref(), Some("s"));
        assert_eq!(latest.sig_url.as_deref(), Some("g"));
        assert!(latest.installable());
        assert_eq!(
            state.offer("hucflix-test-8").map(|r| r.display()),
            Some("Hucflix 9".into())
        );
        assert_eq!(state.offer("hucflix-test-9"), None);
    }

    #[tokio::test]
    async fn reads_githubs_latest_release() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let body = serde_json::json!({
            "tag_name": "v0.13.1",
            "html_url": "https://github.com/RompEmu/RomP/releases/tag/v0.13.1",
            "prerelease": false,
            "draft": false,
            "assets": ALL_FILES.iter().map(|name| serde_json::json!({
                "name": name,
                "browser_download_url": format!("https://github.com/RompEmu/RomP/releases/download/v0.13.1/{name}"),
                "digest": "sha256:00",
            })).collect::<Vec<_>>(),
        });
        Mock::given(method("GET"))
            .and(path("/latest"))
            .and(header("accept", "application/vnd.github+json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let found = latest(
            &reqwest::Client::new(),
            &format!("{}/latest", server.uri()),
            Platform::Windows,
        )
        .await
        .unwrap();
        assert_eq!(found.version, "0.13.1");
        assert_eq!(
            found.download.as_deref(),
            Some("https://github.com/RompEmu/RomP/releases/download/v0.13.1/RomP-0.13.1-windows-x86_64.zip")
        );
    }

    #[tokio::test]
    async fn reads_the_newest_hucflix_prerelease_above_the_build() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let body = serde_json::json!([
            {"tag_name": "v0.14.0", "html_url": "https://github.com/Noah-81/Rompagnons/releases/tag/v0.14.0", "prerelease": false,
             "assets": HUCFLIX_FILES.iter().map(|name| serde_json::json!({
                "name": name,
                "browser_download_url": format!("https://example.com/{name}"),
            })).collect::<Vec<_>>()},
            {"tag_name": "hucflix-test-8", "html_url": "https://github.com/Noah-81/Rompagnons/releases/tag/hucflix-test-8", "prerelease": true,
             "assets": HUCFLIX_FILES.iter().map(|name| serde_json::json!({
                "name": name,
                "browser_download_url": format!("https://example.com/{name}"),
            })).collect::<Vec<_>>()},
            {"tag_name": "hucflix-test-10", "html_url": "https://github.com/Noah-81/Rompagnons/releases/tag/hucflix-test-10", "prerelease": true,
             "assets": HUCFLIX_FILES.iter().map(|name| serde_json::json!({
                "name": name,
                "browser_download_url": format!("https://example.com/{name}"),
            })).collect::<Vec<_>>()},
        ]);
        Mock::given(method("GET"))
            .and(path("/releases"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let found = latest_hucflix(
            &reqwest::Client::new(),
            &format!("{}/releases", server.uri()),
            8,
            Platform::AppImage,
        )
        .await
        .unwrap();
        assert_eq!(found.version, "hucflix-test-10");
        assert_eq!(found.display(), "Hucflix 10");
        assert_eq!(
            found.download.as_deref(),
            Some("https://example.com/RomP-nightly-x86_64.AppImage")
        );
        // Nothing newer than the build itself.
        let result = latest_hucflix(
            &reqwest::Client::new(),
            &format!("{}/releases", server.uri()),
            10,
            Platform::AppImage,
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn a_failed_request_is_an_error() {
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let result = latest(&reqwest::Client::new(), &server.uri(), Platform::Linux).await;
        assert!(result.is_err());
    }
}
