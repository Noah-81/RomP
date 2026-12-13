//! Putting a newer Rompagnons in place of this one, for installs Rompagnons owns: a Mac app, a Windows
//! folder or an AppImage someone downloaded.

use crate::updates::{Platform, Release};
use sha2::{Digest, Sha256, Sha512};
use std::io::Write;
use std::path::{Path, PathBuf};

const STAGING: &str = ".romp-update";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Install {
    MacApp { app: PathBuf },
    WindowsFolder { dir: PathBuf },
    AppImage { file: PathBuf },
}

impl Install {
    /// The folder holding this install, where the update is unpacked so it moves in by renaming.
    pub fn place(&self) -> &Path {
        match self {
            Self::MacApp { app } => app.parent().unwrap_or(app),
            Self::WindowsFolder { dir } => dir,
            Self::AppImage { file } => file.parent().unwrap_or(file),
        }
    }
}

/// How this Rompagnons was installed, when it is one Rompagnons can update itself. Homebrew and the
/// Linux packages have their own way to update.
pub fn install_for(
    platform: Platform,
    exe: &Path,
    appimage: Option<&Path>,
    homebrew: bool,
) -> Option<Install> {
    match platform {
        Platform::MacOs if !homebrew => {
            let app = exe.ancestors().nth(3)?;
            let bundled = app.extension().is_some_and(|e| e == "app")
                && exe.parent()?.ends_with("Contents/MacOS");
            // macOS runs an app opened where it was downloaded from a read-only copy elsewhere.
            let translocated = app
                .components()
                .any(|c| c.as_os_str() == "AppTranslocation");
            (bundled && !translocated).then(|| Install::MacApp {
                app: app.to_path_buf(),
            })
        }
        Platform::Windows => Some(Install::WindowsFolder {
            dir: exe.parent()?.to_path_buf(),
        }),
        Platform::AppImage => Some(Install::AppImage {
            file: appimage?.to_path_buf(),
        }),
        _ => None,
    }
}

/// This Rompagnons's install, when it can update itself and its folder can be changed.
pub fn here() -> Option<Install> {
    let exe = std::env::current_exe().ok()?;
    let appimage = crate::updates::running_appimage();
    install_for(
        Platform::current(),
        &exe,
        appimage.as_deref(),
        crate::updates::homebrew(),
    )
    .filter(|install| writable(install.place()))
}

fn writable(dir: &Path) -> bool {
    tempfile::tempfile_in(dir).is_ok()
}

/// An empty folder beside the install for the update, left over from no earlier one. An
/// `old` inside without the committed marker holds the backups of an update that never
/// finished: it is kept until someone recovers it, never wiped here.
pub fn staging(install: &Install) -> Result<PathBuf, String> {
    let dir = install.place().join(STAGING);
    if has_backups(&dir) {
        let path = dir.join("old").display().to_string();
        return Err(tr::tr!(
            "A previous update left its backups in {path}; recover them first",
            path
        ));
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Marker written into `old` once the swap that filled it succeeded. Backups under it belong
/// to a finished update: `clean_up` removes them at the next start. Without the marker, `old`
/// holds the backups of an interrupted update or a failed rollback and is never wiped.
const COMMITTED: &str = ".committed";

/// Whether the staging folder holds backups that must be kept, those of an update whose swap
/// never finished. The marker of a successful transaction does not count: its backups are
/// cleaned up at the next start instead of blocking every later update.
fn has_backups(staging_dir: &Path) -> bool {
    let old = staging_dir.join("old");
    if old.join(COMMITTED).is_file() {
        return false;
    }
    std::fs::read_dir(&old).is_ok_and(|mut entries| entries.next().is_some())
}

/// The checksum a downloaded file must match: GitHub's SHA-256 of it, or the SHA-512 a
/// Hucflix release publishes in a `.sha512` file beside the download.
enum Checksum {
    Sha256(String),
    Sha512(String),
}

/// The checksum expected for the release's file, read from GitHub's record or from the
/// release's own `.sha512` file.
async fn expected_checksum(http: &reqwest::Client, release: &Release) -> Result<Checksum, String> {
    if let Some(hex) = release
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
    {
        return Ok(Checksum::Sha256(hex.to_string()));
    }
    if let Some(url) = &release.sha512_url {
        let text = http
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| tr::tr!("Could not download the update ({e})", e))?
            .text()
            .await
            .map_err(|e| tr::tr!("Could not download the update ({e})", e))?;
        // A `.sha512` file is `<hex>  <file name>`; take the 128-character hex word.
        let hex = text
            .split_whitespace()
            .find(|word| word.len() == 128 && word.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| tr::tr!("The download did not match its checksum"))?;
        return Ok(Checksum::Sha512(hex.to_string()));
    }
    Err(tr::tr!("GitHub has no checksum for this download"))
}

/// Downloads the release's file for this computer into `staging`, telling `progress` how much
/// has come (0 to 1), and keeps it only when it matches the release's checksum. A Hucflix
/// release must also carry a valid Ed25519 signature of the file, checked with
/// `HUCFLIX_ED25519_PUBLIC_KEY`.
pub async fn download(
    http: &reqwest::Client,
    release: &Release,
    staging: &Path,
    progress: impl Fn(f32),
) -> Result<PathBuf, String> {
    download_with_key(
        http,
        release,
        staging,
        progress,
        &crate::updates::HUCFLIX_ED25519_PUBLIC_KEY,
    )
    .await
}

/// `download`, with the Ed25519 public key injectable so tests can sign with their own pair.
async fn download_with_key(
    http: &reqwest::Client,
    release: &Release,
    staging: &Path,
    progress: impl Fn(f32),
    public_key: &[u8; 32],
) -> Result<PathBuf, String> {
    let (Some(url), Some(file)) = (&release.download, &release.file) else {
        return Err(tr::tr!("This version has no download for this computer"));
    };
    let expected = expected_checksum(http, release).await?;
    let path = staging.join(file);
    let result = async {
        let hex = fetch(http, url, &path, progress, &expected).await?;
        match &expected {
            Checksum::Sha256(want) | Checksum::Sha512(want) if hex.eq_ignore_ascii_case(want) => {}
            _ => return Err(tr::tr!("The download did not match its checksum")),
        }
        // On the Hucflix channel the checksum alone only proves the file isn't corrupt; the
        // signature proves it was published by whoever holds the private key.
        if release.sha512_url.is_some() {
            let signature = release
                .sig_url
                .as_ref()
                .ok_or_else(|| tr::tr!("The update's signature is missing or invalid"))?;
            let bytes = http
                .get(signature)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| tr::tr!("Could not download the update ({e})", e))?
                .bytes()
                .await
                .map_err(|e| tr::tr!("Could not download the update ({e})", e))?;
            verify_signature(&path, &bytes, public_key)?;
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => Ok(path),
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            Err(e)
        }
    }
}

/// Whether `signature` is the Ed25519 signature of `file`'s exact contents under
/// `public_key`. A signature that isn't 64 bytes is refused like an invalid one.
fn verify_signature(file: &Path, signature: &[u8], public_key: &[u8; 32]) -> Result<(), String> {
    let refused = || tr::tr!("The update's signature is missing or invalid");
    if signature.len() != 64 {
        return Err(refused());
    }
    let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public_key)
        .verify(&bytes, signature)
        .map_err(|_| refused())
}

#[cfg(any(target_os = "macos", test))]
const OUR_TEAM: &str = "TeamIdentifier=924P7DYRFC";
#[cfg(any(target_os = "macos", test))]
const NOTARIZED: &str = "source=Notarized Developer ID";

/// Unpacks and checks the downloaded update, then puts it in place of this install. Returns
/// the program to start once this Rompagnons has quit. Nothing changes when it fails.
pub fn install(install: &Install, downloaded: &Path) -> Result<PathBuf, String> {
    let staging = downloaded.parent().ok_or("no staging folder")?;
    let new = staging.join("new");
    let old = staging.join("old");
    for dir in [&new, &old] {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let unpack_failed = |e| tr::tr!("Could not unpack the update ({e})", e);
    match install {
        Install::MacApp { app } => {
            let status = std::process::Command::new("/usr/bin/ditto")
                .args(["-x", "-k"])
                .arg(downloaded)
                .arg(&new)
                .status()
                .map_err(|e| unpack_failed(e.to_string()))?;
            if !status.success() {
                return Err(unpack_failed(status.to_string()));
            }
            let found = only_entry(&new, |p| p.extension().is_some_and(|e| e == "app"))
                .ok_or_else(|| tr::tr!("The update did not contain Rompagnons"))?;
            verify_mac(&found)?;
            swap(&[(found, app.clone())], &old)?;
            Ok(app.clone())
        }
        Install::WindowsFolder { dir } => {
            // Captured before anything is replaced: the new binary must also land under the
            // name this Rompagnons runs as, so the relaunch starts it and not a stale copy.
            let running = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.file_name().map(|n| n.to_string_lossy().into_owned()));
            install_windows(dir, downloaded, &new, &old, running.as_deref())
        }
        Install::AppImage { file } => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(downloaded, std::fs::Permissions::from_mode(0o755))
                    .map_err(|e| e.to_string())?;
            }
            swap(&[(downloaded.to_path_buf(), file.clone())], &old)?;
            Ok(file.clone())
        }
    }
}

/// The names the Windows program is published under: Rompagnons for new shortcuts,
/// romp.exe for the ones and the updaters of installs V9 to V11.
const WINDOWS_EXES: [&str; 2] = ["rompagnons.exe", "romp.exe"];

/// Unpacks a Windows update and swaps it into the install folder. The ZIP may carry the
/// program as rompagnons.exe and/or romp.exe; every exe name already in the install folder,
/// plus `running` (the name this Rompagnons runs under), gets the new binary too, so the
/// shortcuts and the updaters of V9 to V11 installs keep working under any name. Returns the
/// program to start once this Rompagnons has quit. Nothing changes when it fails.
fn install_windows(
    dir: &Path,
    downloaded: &Path,
    new: &Path,
    old: &Path,
    running: Option<&str>,
) -> Result<PathBuf, String> {
    let unpack_failed = |e| tr::tr!("Could not unpack the update ({e})", e);
    let name = downloaded.file_name().unwrap_or_default().to_string_lossy();
    let archive = std::fs::File::open(downloaded).map_err(|e| e.to_string())?;
    crate::external::extract(archive, &name, new).map_err(unpack_failed)?;
    let top = only_entry(new, Path::is_dir)
        .ok_or_else(|| tr::tr!("The update did not contain Rompagnons"))?;
    // The update must carry the program under at least one shipped name.
    let shipped: Vec<&str> = WINDOWS_EXES
        .iter()
        .filter(|exe| top.join(exe).is_file())
        .copied()
        .collect();
    if shipped.is_empty() {
        return Err(tr::tr!("The update did not contain Rompagnons"));
    }
    let mut wanted: Vec<String> = WINDOWS_EXES
        .iter()
        .filter(|exe| top.join(exe).is_file() || dir.join(exe).is_file())
        .map(|exe| exe.to_string())
        .collect();
    if let Some(name) = running {
        if dir.join(name).is_file() && !wanted.iter().any(|n| n == name) {
            wanted.push(name.to_string());
        }
    }
    for exe in &wanted {
        if !top.join(exe).is_file() {
            std::fs::copy(top.join(shipped[0]), top.join(exe)).map_err(|e| e.to_string())?;
        }
    }
    let moves = std::fs::read_dir(&top)
        .map_err(|e| e.to_string())?
        .map(|entry| {
            let entry = entry.map_err(|e| e.to_string())?;
            Ok((entry.path(), dir.join(entry.file_name())))
        })
        .collect::<Result<Vec<_>, String>>()?;
    swap(&moves, old)?;
    Ok(program_to_start(dir, running))
}

/// The program to start after the update: the one this Rompagnons runs under when it is
/// still there (whatever its name), else rompagnons.exe, else romp.exe.
fn program_to_start(dir: &Path, running: Option<&str>) -> PathBuf {
    if let Some(name) = running {
        let program = dir.join(name);
        if program.is_file() {
            return program;
        }
    }
    WINDOWS_EXES
        .iter()
        .map(|exe| dir.join(exe))
        .find(|program| program.is_file())
        .unwrap_or_else(|| dir.join(WINDOWS_EXES[1]))
}

fn only_entry(dir: &Path, wanted: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut found = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| wanted(p));
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// Moves each new file or folder to its place, the one already there going into `old`. When
/// one move fails, the ones already made are undone, so the install is as it was. A swap that
/// completes marks `old` as committed, so its backups are cleaned up at the next start.
fn swap(moves: &[(PathBuf, PathBuf)], old: &Path) -> Result<(), String> {
    // Each entry records whether the new file was actually put in place (`installed`): setting
    // the old file aside and installing the new one are two steps, and the undo only reverses
    // the ones that happened.
    let mut done: Vec<(&Path, &Path, Option<PathBuf>, bool)> = Vec::new();
    for (new, target) in moves {
        let aside = std::fs::symlink_metadata(target)
            .is_ok()
            .then(|| old.join(target.file_name().unwrap_or_default()));
        if let Some(aside) = &aside {
            if let Err(e) = std::fs::rename(target, aside) {
                return Err(rollback(&done, old, e));
            }
        }
        match std::fs::rename(new, target) {
            Ok(()) => done.push((new, target, aside, true)),
            Err(e) => {
                done.push((new, target, aside, false));
                return Err(rollback(&done, old, e));
            }
        }
    }
    // The transaction succeeded: mark its backups, so the next start cleans them up instead of
    // keeping them (and blocking later updates) forever.
    let _ = std::fs::write(old.join(COMMITTED), b"");
    Ok(())
}

/// Undoes the moves already made, in reverse, restoring each file set aside. When an undo
/// fails too, the error says so: the install may be half-updated and the backups stay in `old`
/// until someone recovers them.
fn rollback(
    done: &[(&Path, &Path, Option<PathBuf>, bool)],
    old: &Path,
    cause: std::io::Error,
) -> String {
    let mut failed = String::new();
    for (new, target, aside, installed) in done.iter().rev() {
        // Only a move that put the new file in place has something to move back out.
        if *installed {
            if let Err(e) = std::fs::rename(target, new) {
                failed.push_str(&format!(" {e}"));
            }
        }
        if let Some(aside) = aside {
            if let Err(e) = std::fs::rename(aside, target) {
                failed.push_str(&format!(" {e}"));
            }
        }
    }
    if failed.is_empty() {
        tr::tr!("Could not put the update in place ({cause})", cause)
    } else {
        let kept = old.display().to_string();
        tr::tr!(
            "Could not put the update in place ({cause}), and undoing it failed too ({failed}); the previous files are kept in {kept}",
            cause,
            failed,
            kept
        )
    }
}

#[cfg(any(target_os = "macos", test))]
fn signed_by_us(codesign_details: &str, spctl_report: &str) -> bool {
    codesign_details.lines().any(|l| l.trim() == OUR_TEAM)
        && spctl_report.lines().any(|l| l.trim() == NOTARIZED)
}

/// Whether `app` is signed by Rompagnons's developer and notarized by Apple, as releases are.
#[cfg(target_os = "macos")]
fn verify_mac(app: &Path) -> Result<(), String> {
    let run = |program: &str, args: &[&str]| {
        std::process::Command::new(program)
            .args(args)
            .arg(app)
            .output()
            .map(|out| {
                (
                    out.status.success(),
                    String::from_utf8_lossy(&out.stderr).into_owned(),
                )
            })
            .unwrap_or_default()
    };
    let (intact, _) = run("/usr/bin/codesign", &["--verify", "--deep", "--strict"]);
    let (_, details) = run("/usr/bin/codesign", &["-dv", "--verbose=2"]);
    let (accepted, report) = run("/usr/sbin/spctl", &["--assess", "--type", "execute", "-vv"]);
    if intact && accepted && signed_by_us(&details, &report) {
        Ok(())
    } else {
        tracing::warn!("refused update: {details} {report}");
        Err(tr::tr!("The update isn't signed by Rompagnons' developer"))
    }
}

#[cfg(not(target_os = "macos"))]
fn verify_mac(_app: &Path) -> Result<(), String> {
    Err(tr::tr!("The update isn't signed by Rompagnons' developer"))
}

/// Removes what an earlier update left beside the install, except the backups of an update
/// that never finished, which stay until someone recovers them.
pub fn clean_up(install: &Install) {
    let dir = install.place().join(STAGING);
    if has_backups(&dir) {
        tracing::warn!(
            "keeping the update backups in {}",
            dir.join("old").display()
        );
        return;
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Starts the updated Rompagnons.
pub fn start(program: &Path) -> std::io::Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        let mut open = std::process::Command::new("/usr/bin/open");
        open.arg("-n").arg(program);
        open
    } else {
        std::process::Command::new(program)
    };
    command.spawn().map(drop)
}

/// Writes `url` to `path` and returns its hash in the kind `checksum` asks for.
async fn fetch(
    http: &reqwest::Client,
    url: &str,
    path: &Path,
    progress: impl Fn(f32),
    checksum: &Checksum,
) -> Result<String, String> {
    let mut response = http
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| tr::tr!("Could not download the update ({e})", e))?;
    let total = response.content_length().filter(|&n| n > 0);
    let mut out = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut hasher = match checksum {
        Checksum::Sha256(_) => Hasher::Sha256(Sha256::new()),
        Checksum::Sha512(_) => Hasher::Sha512(Sha512::new()),
    };
    let mut received = 0u64;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| tr::tr!("Could not download the update ({e})", e))?
    {
        out.write_all(&chunk).map_err(|e| e.to_string())?;
        hasher.update(&chunk);
        received += chunk.len() as u64;
        if let Some(total) = total {
            progress((received as f64 / total as f64).min(1.0) as f32);
        }
    }
    out.sync_all().map_err(|e| e.to_string())?;
    Ok(hasher.hex())
}

enum Hasher {
    Sha256(Sha256),
    Sha512(Sha512),
}

impl Hasher {
    fn update(&mut self, chunk: &[u8]) {
        match self {
            Self::Sha256(h) => h.update(chunk),
            Self::Sha512(h) => h.update(chunk),
        }
    }

    fn hex(self) -> String {
        let digest = match self {
            Self::Sha256(h) => h.finalize().to_vec(),
            Self::Sha512(h) => h.finalize().to_vec(),
        };
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn mac(exe: &str, homebrew: bool) -> Option<Install> {
        install_for(Platform::MacOs, Path::new(exe), None, homebrew)
    }

    #[test]
    fn a_mac_app_updates_in_place() {
        assert_eq!(
            mac("/Applications/RomP.app/Contents/MacOS/romp", false),
            Some(Install::MacApp {
                app: PathBuf::from("/Applications/RomP.app")
            })
        );
    }

    #[test]
    fn homebrew_and_translocated_apps_do_not() {
        assert_eq!(
            mac("/Applications/RomP.app/Contents/MacOS/romp", true),
            None
        );
        assert_eq!(
            mac(
                "/private/var/folders/x/AppTranslocation/ABC/d/RomP.app/Contents/MacOS/romp",
                false
            ),
            None
        );
        assert_eq!(mac("/Users/a/src/RomP/target/debug/romp", false), None);
    }

    #[test]
    fn windows_updates_its_folder() {
        assert_eq!(
            install_for(
                Platform::Windows,
                Path::new("C:/Games/RomP/romp.exe"),
                None,
                false
            ),
            Some(Install::WindowsFolder {
                dir: PathBuf::from("C:/Games/RomP")
            })
        );
    }

    #[test]
    fn an_appimage_updates_its_file() {
        let exe = Path::new("/tmp/.mount_x/usr/bin/romp");
        assert_eq!(
            install_for(
                Platform::AppImage,
                exe,
                Some(Path::new("/home/a/RomP.AppImage")),
                false
            ),
            Some(Install::AppImage {
                file: PathBuf::from("/home/a/RomP.AppImage")
            })
        );
        assert_eq!(install_for(Platform::AppImage, exe, None, false), None);
    }

    #[test]
    fn packages_do_not() {
        for platform in [Platform::Deb, Platform::Rpm, Platform::Linux] {
            assert_eq!(
                install_for(platform, Path::new("/usr/bin/romp"), None, false),
                None
            );
        }
    }

    #[test]
    fn each_install_says_which_folder_holds_it() {
        let app = Install::MacApp {
            app: PathBuf::from("/Applications/RomP.app"),
        };
        assert_eq!(app.place(), Path::new("/Applications"));
        let image = Install::AppImage {
            file: PathBuf::from("/home/a/RomP.AppImage"),
        };
        assert_eq!(image.place(), Path::new("/home/a"));
    }

    #[test]
    fn a_normal_folder_is_writable() {
        let dir = tempfile::tempdir().unwrap();
        assert!(writable(dir.path()));
        assert!(!writable(&dir.path().join("missing")));
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_is_not_writable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = writable(dir.path());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!result);
    }

    async fn serve(body: &'static [u8], status: u16) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/RomP.zip"))
            .respond_with(wiremock::ResponseTemplate::new(status).set_body_bytes(body))
            .mount(&server)
            .await;
        server
    }

    fn offered(server: &wiremock::MockServer, digest: Option<String>) -> Release {
        Release {
            version: "0.31.0".into(),
            page: "https://example.com".into(),
            download: Some(format!("{}/RomP.zip", server.uri())),
            file: Some("RomP.zip".into()),
            digest,
            sha512_url: None,
            sig_url: None,
        }
    }

    fn sha(bytes: &[u8]) -> Option<String> {
        Some(format!("sha256:{}", crate::cores::sha256_hex(bytes)))
    }

    fn sha512_hex(bytes: &[u8]) -> String {
        use sha2::Digest;
        let mut hasher = sha2::Sha512::new();
        hasher.update(bytes);
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Serves the download at /Rompagnons.zip, its `.sha512` at /Rompagnons.zip.sha512 and its `.sig`
    /// at /Rompagnons.zip.sig, when `sig` is given.
    async fn serve_hucflix(
        body: &'static [u8],
        checksum: String,
        sig: Option<Vec<u8>>,
    ) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/RomP.zip"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::path("/RomP.zip.sha512"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_string(format!("{checksum}  RomP-nightly-windows-x86_64.zip\n")),
            )
            .mount(&server)
            .await;
        if let Some(sig) = sig {
            wiremock::Mock::given(wiremock::matchers::path("/RomP.zip.sig"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(sig))
                .mount(&server)
                .await;
        }
        server
    }

    fn hucflix_offered(server: &wiremock::MockServer) -> Release {
        Release {
            version: "hucflix-test-9".into(),
            page: "https://example.com".into(),
            download: Some(format!("{}/RomP.zip", server.uri())),
            file: Some("RomP-nightly-windows-x86_64.zip".into()),
            digest: None,
            sha512_url: Some(format!("{}/RomP.zip.sha512", server.uri())),
            sig_url: Some(format!("{}/RomP.zip.sig", server.uri())),
        }
    }

    /// A throwaway Ed25519 key pair for tests, never the real Hucflix private key.
    fn test_key_pair() -> (ring::signature::Ed25519KeyPair, [u8; 32]) {
        use ring::signature::KeyPair;
        let rng = ring::rand::SystemRandom::new();
        let doc = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = ring::signature::Ed25519KeyPair::from_pkcs8(doc.as_ref()).unwrap();
        let mut public = [0u8; 32];
        public.copy_from_slice(pair.public_key().as_ref());
        (pair, public)
    }

    #[tokio::test]
    async fn a_hucflix_download_that_matches_its_sha512_and_signature_is_kept() {
        let (pair, public) = test_key_pair();
        let sig = pair.sign(b"new romp").as_ref().to_vec();
        let server = serve_hucflix(b"new romp", sha512_hex(b"new romp"), Some(sig)).await;
        let staging = tempfile::tempdir().unwrap();
        let file = download_with_key(
            &reqwest::Client::new(),
            &hucflix_offered(&server),
            staging.path(),
            |_| {},
            &public,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new romp");
    }

    #[tokio::test]
    async fn a_hucflix_download_with_a_wrong_sha512_is_refused() {
        let (pair, public) = test_key_pair();
        let sig = pair.sign(b"new romp").as_ref().to_vec();
        let server = serve_hucflix(b"tampered", sha512_hex(b"new romp"), Some(sig)).await;
        let staging = tempfile::tempdir().unwrap();
        let result = download_with_key(
            &reqwest::Client::new(),
            &hucflix_offered(&server),
            staging.path(),
            |_| {},
            &public,
        )
        .await;
        assert!(result.is_err());
        assert_eq!(left_in(staging.path()), 0);
    }

    #[tokio::test]
    async fn a_hucflix_download_without_a_readable_sha512_file_is_refused() {
        let server = serve_hucflix(b"new romp", "not a checksum".into(), None).await;
        let staging = tempfile::tempdir().unwrap();
        let result = download(
            &reqwest::Client::new(),
            &hucflix_offered(&server),
            staging.path(),
            |_| {},
        )
        .await;
        assert!(result.is_err());
        assert_eq!(left_in(staging.path()), 0);
    }

    #[tokio::test]
    async fn a_hucflix_download_without_a_sig_asset_is_refused() {
        // The release lists no .sig at all.
        let server = serve_hucflix(b"new romp", sha512_hex(b"new romp"), None).await;
        let staging = tempfile::tempdir().unwrap();
        let mut release = hucflix_offered(&server);
        release.sig_url = None;
        let result = download(&reqwest::Client::new(), &release, staging.path(), |_| {}).await;
        assert!(result.is_err());
        assert_eq!(left_in(staging.path()), 0);
        // The release lists a .sig but it cannot be downloaded.
        let server = serve_hucflix(b"new romp", sha512_hex(b"new romp"), None).await;
        let staging = tempfile::tempdir().unwrap();
        let result = download(
            &reqwest::Client::new(),
            &hucflix_offered(&server),
            staging.path(),
            |_| {},
        )
        .await;
        assert!(result.is_err());
        assert_eq!(left_in(staging.path()), 0);
    }

    #[tokio::test]
    async fn a_hucflix_download_with_a_truncated_sig_is_refused() {
        let (pair, public) = test_key_pair();
        let mut sig = pair.sign(b"new romp").as_ref().to_vec();
        sig.truncate(63);
        let server = serve_hucflix(b"new romp", sha512_hex(b"new romp"), Some(sig)).await;
        let staging = tempfile::tempdir().unwrap();
        let result = download_with_key(
            &reqwest::Client::new(),
            &hucflix_offered(&server),
            staging.path(),
            |_| {},
            &public,
        )
        .await;
        assert!(result.is_err());
        assert_eq!(left_in(staging.path()), 0);
    }

    #[tokio::test]
    async fn a_hucflix_download_changed_by_one_byte_after_signing_is_refused() {
        let (pair, public) = test_key_pair();
        let sig = pair.sign(b"new romp").as_ref().to_vec();
        // The checksum matches the tampered file, so only the signature can refuse it.
        let server = serve_hucflix(b"new romq", sha512_hex(b"new romq"), Some(sig)).await;
        let staging = tempfile::tempdir().unwrap();
        let result = download_with_key(
            &reqwest::Client::new(),
            &hucflix_offered(&server),
            staging.path(),
            |_| {},
            &public,
        )
        .await;
        assert!(result.is_err());
        assert_eq!(left_in(staging.path()), 0);
    }

    #[tokio::test]
    async fn a_hucflix_download_signed_by_another_key_is_refused() {
        let (signer, _) = test_key_pair();
        let (_, other_public) = test_key_pair();
        let sig = signer.sign(b"new romp").as_ref().to_vec();
        let server = serve_hucflix(b"new romp", sha512_hex(b"new romp"), Some(sig)).await;
        let staging = tempfile::tempdir().unwrap();
        let result = download_with_key(
            &reqwest::Client::new(),
            &hucflix_offered(&server),
            staging.path(),
            |_| {},
            &other_public,
        )
        .await;
        assert!(result.is_err());
        assert_eq!(left_in(staging.path()), 0);
    }

    #[test]
    fn an_openssl_ed25519_signature_is_accepted() {
        // The publishing side signs with `openssl pkeyutl -sign -rawin`; make a test key and
        // a signed file that way in a temp dir, never touching the real Hucflix key.
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("test-ed25519.pem");
        let file = dir.path().join("RomP-nightly-windows-x86_64.zip");
        let sig = dir.path().join("RomP-nightly-windows-x86_64.zip.sig");
        let run = |program: &str, args: &[&std::ffi::OsStr]| {
            let out = std::process::Command::new(program)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{program} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(
            "openssl",
            &[
                "genpkey".as_ref(),
                "-algorithm".as_ref(),
                "ed25519".as_ref(),
                "-out".as_ref(),
                &key.as_os_str(),
            ],
        );
        std::fs::write(&file, b"signed by openssl").unwrap();
        run(
            "openssl",
            &[
                "pkeyutl".as_ref(),
                "-sign".as_ref(),
                "-rawin".as_ref(),
                "-inkey".as_ref(),
                &key.as_os_str(),
                "-in".as_ref(),
                &file.as_os_str(),
                "-out".as_ref(),
                &sig.as_os_str(),
            ],
        );
        // The raw public key is the last 32 bytes of the DER SubjectPublicKeyInfo.
        let der = dir.path().join("pub.der");
        run(
            "openssl",
            &[
                "pkey".as_ref(),
                "-in".as_ref(),
                &key.as_os_str(),
                "-pubout".as_ref(),
                "-outform".as_ref(),
                "DER".as_ref(),
                "-out".as_ref(),
                &der.as_os_str(),
            ],
        );
        let der = std::fs::read(&der).unwrap();
        let mut public = [0u8; 32];
        public.copy_from_slice(&der[der.len() - 32..]);
        let signature = std::fs::read(&sig).unwrap();
        assert_eq!(signature.len(), 64);
        assert!(verify_signature(&file, &signature, &public).is_ok());
        // One changed byte and the same signature no longer verifies.
        std::fs::write(&file, b"signed by openssl!").unwrap();
        assert!(verify_signature(&file, &signature, &public).is_err());
    }

    fn left_in(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[tokio::test]
    async fn a_download_that_matches_its_digest_is_kept() {
        let server = serve(b"new romp", 200).await;
        let staging = tempfile::tempdir().unwrap();
        let seen = std::sync::Mutex::new(Vec::new());
        let file = download(
            &reqwest::Client::new(),
            &offered(&server, sha(b"new romp")),
            staging.path(),
            |p| seen.lock().unwrap().push(p),
        )
        .await
        .unwrap();
        assert_eq!(file, staging.path().join("RomP.zip"));
        assert_eq!(std::fs::read(&file).unwrap(), b"new romp");
        assert_eq!(seen.lock().unwrap().last(), Some(&1.0));
    }

    #[tokio::test]
    async fn a_download_without_a_digest_is_refused() {
        let server = serve(b"new romp", 200).await;
        let staging = tempfile::tempdir().unwrap();
        let result = download(
            &reqwest::Client::new(),
            &offered(&server, None),
            staging.path(),
            |_| {},
        )
        .await;
        assert!(result.is_err());
        assert_eq!(left_in(staging.path()), 0);
    }

    #[tokio::test]
    async fn a_download_that_does_not_match_is_refused() {
        let server = serve(b"tampered", 200).await;
        let staging = tempfile::tempdir().unwrap();
        let result = download(
            &reqwest::Client::new(),
            &offered(&server, sha(b"new romp")),
            staging.path(),
            |_| {},
        )
        .await;
        assert!(result.is_err());
        assert_eq!(left_in(staging.path()), 0);
    }

    #[tokio::test]
    async fn a_failed_download_leaves_nothing() {
        let server = serve(b"", 404).await;
        let staging = tempfile::tempdir().unwrap();
        let result = download(
            &reqwest::Client::new(),
            &offered(&server, sha(b"")),
            staging.path(),
            |_| {},
        )
        .await;
        assert!(result.is_err());
        assert_eq!(left_in(staging.path()), 0);
    }

    #[tokio::test]
    async fn a_release_without_a_file_for_this_computer_is_refused() {
        let server = serve(b"new romp", 200).await;
        let staging = tempfile::tempdir().unwrap();
        let mut release = offered(&server, sha(b"new romp"));
        release.download = None;
        release.file = None;
        let result = download(&reqwest::Client::new(), &release, staging.path(), |_| {}).await;
        assert!(result.is_err());
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn staging_starts_empty_beside_the_install() {
        let dir = tempfile::tempdir().unwrap();
        let install = Install::WindowsFolder {
            dir: dir.path().to_path_buf(),
        };
        let first = staging(&install).unwrap();
        assert_eq!(first, dir.path().join(".romp-update"));
        std::fs::write(first.join("old"), b"x").unwrap();
        let again = staging(&install).unwrap();
        assert_eq!(left_in(&again), 0);
    }

    #[test]
    fn signed_by_us_needs_our_team_and_notarization() {
        let ours = "Identifier=com.rompemu.romp\nTeamIdentifier=924P7DYRFC\n";
        let notarized = "RomP.app: accepted\nsource=Notarized Developer ID\n";
        assert!(signed_by_us(ours, notarized));
        assert!(!signed_by_us("TeamIdentifier=ABCDE12345\n", notarized));
        assert!(!signed_by_us(
            ours,
            "RomP.app: accepted\nsource=Developer ID\n"
        ));
        assert!(!signed_by_us(
            "Signature=adhoc\nTeamIdentifier=not set\n",
            "RomP.app: rejected\n"
        ));
    }

    fn windows_zip(path: &Path, folder: &str, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, bytes) in files {
            zip.start_file(
                format!("{folder}/{name}"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn windows_swap_puts_the_new_files_in_place() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("romp.exe"), b"old").unwrap();
        std::fs::create_dir(dir.path().join("shaders")).unwrap();
        std::fs::write(dir.path().join("shaders/a"), b"").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"mine").unwrap();
        let install = Install::WindowsFolder {
            dir: dir.path().to_path_buf(),
        };
        let staged = staging(&install).unwrap();
        let downloaded = staged.join("RomP-0.31.0-windows-x86_64.zip");
        windows_zip(
            &downloaded,
            "Rompagnons-0.31.0-windows-x86_64",
            &[
                ("romp.exe", b"new"),
                ("romp-runner.exe", b"runner"),
                ("shaders/b", b""),
            ],
        );
        let program = self::install(&install, &downloaded).unwrap();
        assert_eq!(program, dir.path().join("romp.exe"));
        assert_eq!(std::fs::read(dir.path().join("romp.exe")).unwrap(), b"new");
        assert!(dir.path().join("romp-runner.exe").is_file());
        assert!(dir.path().join("shaders/b").is_file());
        assert!(!dir.path().join("shaders/a").exists());
        assert_eq!(
            std::fs::read(dir.path().join("notes.txt")).unwrap(),
            b"mine"
        );
    }

    #[test]
    fn a_windows_zip_with_both_exes_updates_both_names() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("romp.exe"), b"old").unwrap();
        let install = Install::WindowsFolder {
            dir: dir.path().to_path_buf(),
        };
        let staged = staging(&install).unwrap();
        let downloaded = staged.join("Rompagnons-nightly-windows-x86_64.zip");
        windows_zip(
            &downloaded,
            "Rompagnons-nightly-windows-x86_64",
            &[
                ("rompagnons.exe", b"new"),
                ("romp.exe", b"new"),
                ("romp-runner.exe", b"runner"),
            ],
        );
        let program = self::install(&install, &downloaded).unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("rompagnons.exe")).unwrap(),
            b"new"
        );
        assert_eq!(std::fs::read(dir.path().join("romp.exe")).unwrap(), b"new");
        // The test runner's own exe is neither name, so the preferred one is started.
        assert_eq!(program, dir.path().join("rompagnons.exe"));
    }

    #[test]
    fn a_windows_zip_with_one_exe_also_updates_the_other_name_in_the_install() {
        // A V9 to V11 install runs romp.exe; the new ZIP only carries rompagnons.exe.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("romp.exe"), b"old").unwrap();
        let install = Install::WindowsFolder {
            dir: dir.path().to_path_buf(),
        };
        let staged = staging(&install).unwrap();
        let downloaded = staged.join("Rompagnons-nightly-windows-x86_64.zip");
        windows_zip(
            &downloaded,
            "Rompagnons-nightly-windows-x86_64",
            &[("rompagnons.exe", b"new")],
        );
        self::install(&install, &downloaded).unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("rompagnons.exe")).unwrap(),
            b"new"
        );
        assert_eq!(std::fs::read(dir.path().join("romp.exe")).unwrap(), b"new");

        // And the reverse: the install only has rompagnons.exe, the ZIP only romp.exe.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("rompagnons.exe"), b"old").unwrap();
        let install = Install::WindowsFolder {
            dir: dir.path().to_path_buf(),
        };
        let staged = staging(&install).unwrap();
        let downloaded = staged.join("RomP-nightly-windows-x86_64.zip");
        windows_zip(
            &downloaded,
            "RomP-nightly-windows-x86_64",
            &[("romp.exe", b"new")],
        );
        self::install(&install, &downloaded).unwrap();
        assert_eq!(std::fs::read(dir.path().join("romp.exe")).unwrap(), b"new");
        assert_eq!(
            std::fs::read(dir.path().join("rompagnons.exe")).unwrap(),
            b"new"
        );
    }

    #[test]
    fn a_windows_zip_without_any_exe_is_refused_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("romp.exe"), b"old").unwrap();
        let install = Install::WindowsFolder {
            dir: dir.path().to_path_buf(),
        };
        let staged = staging(&install).unwrap();
        let downloaded = staged.join("Rompagnons-nightly-windows-x86_64.zip");
        windows_zip(
            &downloaded,
            "Rompagnons-nightly-windows-x86_64",
            &[("README.md", b"docs")],
        );
        assert!(self::install(&install, &downloaded).is_err());
        assert_eq!(std::fs::read(dir.path().join("romp.exe")).unwrap(), b"old");
        assert!(!dir.path().join("README.md").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_windows_install_leaves_both_exe_names_as_they_were() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("romp.exe"), b"old").unwrap();
        std::fs::write(dir.path().join("rompagnons.exe"), b"old too").unwrap();
        let install = Install::WindowsFolder {
            dir: dir.path().to_path_buf(),
        };
        let staged = staging(&install).unwrap();
        let downloaded = staged.join("Rompagnons-nightly-windows-x86_64.zip");
        windows_zip(
            &downloaded,
            "Rompagnons-nightly-windows-x86_64",
            &[("rompagnons.exe", b"new"), ("romp.exe", b"new")],
        );
        // A read-only install folder makes the very first move fail.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = self::install(&install, &downloaded);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
        assert_eq!(std::fs::read(dir.path().join("romp.exe")).unwrap(), b"old");
        assert_eq!(
            std::fs::read(dir.path().join("rompagnons.exe")).unwrap(),
            b"old too"
        );
    }

    #[test]
    fn the_program_to_start_is_the_running_exe_when_it_is_still_there() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("romp.exe"), b"").unwrap();
        std::fs::write(dir.path().join("rompagnons.exe"), b"").unwrap();
        assert_eq!(
            program_to_start(dir.path(), Some("romp.exe")),
            dir.path().join("romp.exe")
        );
        assert_eq!(
            program_to_start(dir.path(), Some("rompagnons.exe")),
            dir.path().join("rompagnons.exe")
        );
        // A custom name the app was started under, still there: it is started again.
        std::fs::write(dir.path().join("mon-romp.exe"), b"").unwrap();
        assert_eq!(
            program_to_start(dir.path(), Some("mon-romp.exe")),
            dir.path().join("mon-romp.exe")
        );
        // Another program (a test runner): the preferred shipped name wins.
        assert_eq!(
            program_to_start(dir.path(), Some("something-else")),
            dir.path().join("rompagnons.exe")
        );
        assert_eq!(
            program_to_start(dir.path(), None),
            dir.path().join("rompagnons.exe")
        );
        std::fs::remove_file(dir.path().join("rompagnons.exe")).unwrap();
        assert_eq!(
            program_to_start(dir.path(), None),
            dir.path().join("romp.exe")
        );
    }

    #[test]
    fn a_windows_install_also_updates_the_name_the_app_runs_under() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("romp.exe"), b"old").unwrap();
        std::fs::write(dir.path().join("mon-romp.exe"), b"old").unwrap();
        let new = dir.path().join("new");
        let old = dir.path().join("old");
        std::fs::create_dir_all(&new).unwrap();
        std::fs::create_dir_all(&old).unwrap();
        let downloaded = dir.path().join("Rompagnons-nightly-windows-x86_64.zip");
        windows_zip(
            &downloaded,
            "Rompagnons-nightly-windows-x86_64",
            &[("rompagnons.exe", b"new")],
        );
        let program =
            install_windows(dir.path(), &downloaded, &new, &old, Some("mon-romp.exe")).unwrap();
        // The relaunch goes to the very name the app was started under, now updated.
        assert_eq!(program, dir.path().join("mon-romp.exe"));
        assert_eq!(
            std::fs::read(dir.path().join("mon-romp.exe")).unwrap(),
            b"new"
        );
        assert_eq!(std::fs::read(dir.path().join("romp.exe")).unwrap(), b"new");
        assert_eq!(
            std::fs::read(dir.path().join("rompagnons.exe")).unwrap(),
            b"new"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_rollback_that_fails_too_is_reported_instead_of_ignored() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let new = dir.path().join("new");
        let old = dir.path().join("old");
        std::fs::create_dir_all(&new).unwrap();
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(new.join("a"), b"new").unwrap();
        std::fs::write(dir.path().join("a"), b"old").unwrap();
        // A read-only `new` makes the undo's rename back into it fail, and the missing
        // `old/a` makes the backup unrestorable: both errors must surface.
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o555)).unwrap();
        let new_a = new.join("a");
        let dir_a = dir.path().join("a");
        let old_a = old.join("a");
        let done = [(new_a.as_path(), dir_a.as_path(), Some(old_a), true)];
        let cause = std::io::Error::new(std::io::ErrorKind::Other, "boom");
        let err = rollback(&done, &old, cause);
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.contains("undoing it failed"), "{err}");
        assert!(err.contains("kept in"), "{err}");
        // Nothing was undone.
        assert_eq!(std::fs::read(dir.path().join("a")).unwrap(), b"old");
    }

    #[test]
    fn staging_refuses_to_wipe_the_backups_of_a_failed_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let install = Install::WindowsFolder {
            dir: dir.path().to_path_buf(),
        };
        std::fs::create_dir_all(dir.path().join(".romp-update/old")).unwrap();
        std::fs::write(dir.path().join(".romp-update/old/romp.exe"), b"backup").unwrap();
        assert!(staging(&install).is_err());
        assert!(dir.path().join(".romp-update/old/romp.exe").is_file());
        // Recovered by hand, staging works again.
        std::fs::remove_dir_all(dir.path().join(".romp-update")).unwrap();
        assert!(staging(&install).is_ok());
    }

    #[test]
    fn a_move_failing_after_the_old_file_was_set_aside_is_undone_without_a_failed_undo() {
        let dir = tempfile::tempdir().unwrap();
        let new = dir.path().join("new");
        let old = dir.path().join("old");
        std::fs::create_dir_all(&new).unwrap();
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(dir.path().join("README.md"), b"old readme").unwrap();
        // No new/README.md: the move fails after the old one was set aside. The undo only has
        // to put the old file back, and must not report a failed undo for the absent new one.
        let moves = [(new.join("README.md"), dir.path().join("README.md"))];
        let err = swap(&moves, &old).unwrap_err();
        assert!(!err.contains("undoing it failed"), "{err}");
        assert_eq!(
            std::fs::read(dir.path().join("README.md")).unwrap(),
            b"old readme"
        );
        assert!(!old.join("README.md").exists());
    }

    #[test]
    fn a_successful_update_marks_its_backups_and_they_are_cleaned_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("romp.exe"), b"old").unwrap();
        let install = Install::WindowsFolder {
            dir: dir.path().to_path_buf(),
        };
        let staged = staging(&install).unwrap();
        let downloaded = staged.join("Rompagnons-nightly-windows-x86_64.zip");
        windows_zip(
            &downloaded,
            "Rompagnons-nightly-windows-x86_64",
            &[("romp.exe", b"new")],
        );
        self::install(&install, &downloaded).unwrap();
        assert_eq!(std::fs::read(dir.path().join("romp.exe")).unwrap(), b"new");
        // The finished transaction left its backups behind, marked as committed.
        assert!(staged.join("old/romp.exe").is_file());
        assert!(staged.join("old/.committed").is_file());
        // They do not block the next update...
        let again = staging(&install).unwrap();
        assert_eq!(left_in(&again), 0);
        // ...and the next start cleans them up.
        clean_up(&install);
        assert!(!dir.path().join(".romp-update").exists());
    }

    #[test]
    fn a_failed_swap_puts_the_old_files_back() {
        let dir = tempfile::tempdir().unwrap();
        let new = dir.path().join("new");
        let old = dir.path().join("old");
        std::fs::create_dir_all(&new).unwrap();
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(dir.path().join("romp.exe"), b"old").unwrap();
        std::fs::write(dir.path().join("README.md"), b"old readme").unwrap();
        std::fs::write(new.join("romp.exe"), b"new").unwrap();
        let moves = [
            (new.join("romp.exe"), dir.path().join("romp.exe")),
            (new.join("README.md"), dir.path().join("README.md")),
        ];
        assert!(swap(&moves, &old).is_err());
        assert_eq!(std::fs::read(dir.path().join("romp.exe")).unwrap(), b"old");
        assert_eq!(
            std::fs::read(dir.path().join("README.md")).unwrap(),
            b"old readme"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_appimage_swap_replaces_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("RomP.AppImage");
        std::fs::write(&file, b"old").unwrap();
        let install = Install::AppImage { file: file.clone() };
        let staged = staging(&install).unwrap();
        let downloaded = staged.join("RomP-0.31.0-x86_64.AppImage");
        std::fs::write(&downloaded, b"new").unwrap();
        assert_eq!(self::install(&install, &downloaded).unwrap(), file);
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111);
    }

    #[test]
    fn clean_up_removes_leftovers_and_minds_none() {
        let dir = tempfile::tempdir().unwrap();
        let install = Install::WindowsFolder {
            dir: dir.path().to_path_buf(),
        };
        clean_up(&install);
        std::fs::create_dir_all(dir.path().join(".romp-update/new/shaders")).unwrap();
        std::fs::write(dir.path().join(".romp-update/junk"), b"").unwrap();
        clean_up(&install);
        assert!(!dir.path().join(".romp-update").exists());
    }

    #[test]
    fn clean_up_keeps_the_backups_of_a_failed_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let install = Install::WindowsFolder {
            dir: dir.path().to_path_buf(),
        };
        std::fs::create_dir_all(dir.path().join(".romp-update/old")).unwrap();
        std::fs::write(dir.path().join(".romp-update/old/romp.exe"), b"backup").unwrap();
        std::fs::write(dir.path().join(".romp-update/junk"), b"").unwrap();
        clean_up(&install);
        assert!(dir.path().join(".romp-update/old/romp.exe").is_file());
    }
}
