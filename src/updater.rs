//! Updates from the GitHub releases of LADON.
//!
//! The window lists the releases of this repository, finds the newest build that is newer than the
//! running one, and downloads its setup zip. A download is kept only when its SHA-256 matches the
//! `SHA256SUMS` file of the same release (and the digest that GitHub lists for the asset, when it
//! lists one). Only addresses under this repository's release download path are fetched.
//!
//! Installing is done by a PowerShell script that waits for the window to close. The script expands
//! the verified zip and runs its silent installer, then starts the installed window again.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Releases of this repository, newest first, as the GitHub API lists them. Pre-releases are included:
/// LADON builds are published as pre-releases.
pub const RELEASES_API: &str = "https://api.github.com/repos/UlyssesLeoLee/LADON/releases?per_page=30";
/// Assets are fetched only from this prefix, the release download path of the repository.
pub const DOWNLOAD_PREFIX: &str = "https://github.com/UlyssesLeoLee/LADON/releases/download/";
/// Largest setup zip accepted. The release zip is about 30 MB.
pub const MAX_DOWNLOAD_BYTES: u64 = 200 * 1024 * 1024;
/// Largest checksum file accepted.
const MAX_SUMS_BYTES: u64 = 1024 * 1024;
/// Downloads are retried when the transfer fails or its checksum does not match.
const DOWNLOAD_ATTEMPTS: u32 = 3;
/// Identifies the client to GitHub. It names the product only.
const USER_AGENT: &str = "LADON-Explorer";
/// Windows PowerShell script that installs a verified update after the window has closed.
pub const APPLY_SCRIPT_NAME: &str = "apply-update.ps1";
/// Log of the update script, in the update folder.
pub const UPDATE_LOG_NAME: &str = "update.log";

/// A LADON version: `major.minor.patch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub u64, pub u64, pub u64);

impl Version {
    /// Reads `0.5.0` or `v0.5.0`. Pre-release and build suffixes are refused, so a tag such as `v0.5.0-rc1`
    /// is never offered as an update.
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let mut parts = text.split('.');
        let major = number(parts.next()?)?;
        let minor = number(parts.next()?)?;
        let patch = number(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Version(major, minor, patch))
    }
}

fn number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// One file of a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// The digest that GitHub lists, as `sha256:<hex>`, when it lists one.
    pub digest: Option<String>,
}

/// A published release whose tag reads as a version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub version: Version,
    pub assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<RawAsset>,
}

#[derive(Deserialize)]
struct RawAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

/// Reads the release list of the GitHub API. Drafts and tags that are not versions are left out.
pub fn parse_releases(json: &str) -> Result<Vec<Release>> {
    let raw: Vec<RawRelease> = serde_json::from_str(json).context("the release list is not JSON")?;
    Ok(raw
        .into_iter()
        .filter(|release| !release.draft)
        .filter_map(|release| {
            let version = Version::parse(&release.tag_name)?;
            let assets = release
                .assets
                .into_iter()
                .map(|asset| Asset {
                    name: asset.name,
                    url: asset.browser_download_url,
                    size: asset.size,
                    digest: asset.digest,
                })
                .collect();
            Some(Release { tag: release.tag_name, version, assets })
        })
        .collect())
}

/// Name of the setup zip of a version, as the release workflow publishes it.
pub fn setup_zip_name(version: Version) -> String {
    format!("LADON-{version}-Setup.zip")
}

/// Name of the checksum file of a version, as the release workflow publishes it.
pub fn sums_name(version: Version) -> String {
    format!("SHA256SUMS-{version}.txt")
}

fn find_asset<'a>(release: &'a Release, name: &str) -> Option<&'a Asset> {
    release.assets.iter().find(|asset| asset.name == name)
}

/// The newest release that is newer than `current` and has both its setup zip and its checksums.
pub fn newest_update(releases: &[Release], current: Version) -> Option<&Release> {
    releases
        .iter()
        .filter(|release| release.version > current)
        .filter(|release| {
            find_asset(release, &setup_zip_name(release.version)).is_some()
                && find_asset(release, &sums_name(release.version)).is_some()
        })
        .max_by_key(|release| release.version)
}

/// The SHA-256 (lowercase hex) that a checksum file gives for `file_name`. Each line has the form
/// `<hash>  <name>`, and the name may carry the `*` marker of binary mode.
pub fn checksum_for(sums: &str, file_name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim_start().trim_start_matches('*');
        (name == file_name && is_sha256_hex(hash)).then(|| hash.to_ascii_lowercase())
    })
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// SHA-256 of `bytes`, as lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(300))
        .build()
        .context("cannot prepare the network client")
}

/// Lists the releases from `url` (the GitHub API address).
pub async fn fetch_releases(client: &reqwest::Client, url: &str) -> Result<Vec<Release>> {
    let response = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .context("cannot reach GitHub")?;
    if !response.status().is_success() {
        bail!("GitHub answered {}", response.status());
    }
    let text = response.text().await.context("cannot read the release list")?;
    parse_releases(&text)
}

/// The newest published update for a window running `current`, or None when it is up to date.
pub async fn latest_update(current: Version) -> Result<Option<Release>> {
    let releases = fetch_releases(&client()?, RELEASES_API).await?;
    Ok(newest_update(&releases, current).cloned())
}

/// Downloads the setup zip of `release` into `dest_dir` and checks it against the release's checksums.
/// The file is kept only when the checksum matches; a failed transfer is retried.
pub async fn download_verified(release: &Release, dest_dir: &Path) -> Result<PathBuf> {
    download_verified_from(&client()?, release, DOWNLOAD_PREFIX, dest_dir).await
}

/// `download_verified` with the client and the allowed address prefix given by the caller.
pub async fn download_verified_from(
    client: &reqwest::Client,
    release: &Release,
    allowed_prefix: &str,
    dest_dir: &Path,
) -> Result<PathBuf> {
    let zip_name = setup_zip_name(release.version);
    let zip = find_asset(release, &zip_name).ok_or_else(|| anyhow!("release {} has no {zip_name}", release.tag))?;
    let sums = find_asset(release, &sums_name(release.version))
        .ok_or_else(|| anyhow!("release {} has no checksum file", release.tag))?;
    for url in [&zip.url, &sums.url] {
        if !url.starts_with(allowed_prefix) {
            bail!("the download address is not on the LADON release page");
        }
    }
    if zip.size > MAX_DOWNLOAD_BYTES {
        bail!("{zip_name} is larger than the update limit");
    }

    let sums_bytes = fetch_bytes(client, &sums.url, MAX_SUMS_BYTES).await?;
    let sums_text = String::from_utf8(sums_bytes).context("the checksum file is not text")?;
    let expected = checksum_for(&sums_text, &zip_name)
        .ok_or_else(|| anyhow!("the checksum file does not list {zip_name}"))?;
    if let Some(listed) = zip.digest.as_deref().and_then(|digest| digest.strip_prefix("sha256:")) {
        if !listed.eq_ignore_ascii_case(&expected) {
            bail!("the release digest and the checksum file disagree");
        }
    }

    fs::create_dir_all(dest_dir).context("cannot create the update folder")?;
    let target = dest_dir.join(&zip_name);
    let part = dest_dir.join(format!("{zip_name}.part"));
    let mut last_problem = String::from("no attempt");
    for _ in 0..DOWNLOAD_ATTEMPTS {
        match fetch_bytes(client, &zip.url, MAX_DOWNLOAD_BYTES).await {
            Ok(bytes) if sha256_hex(&bytes) == expected => {
                fs::write(&part, &bytes).context("cannot save the update")?;
                if target.exists() {
                    fs::remove_file(&target).context("cannot replace the earlier download")?;
                }
                fs::rename(&part, &target).context("cannot save the update")?;
                return Ok(target);
            }
            Ok(_) => last_problem = "the checksum does not match".to_string(),
            Err(err) => last_problem = err.to_string(),
        }
    }
    let _ = fs::remove_file(&part);
    bail!("{zip_name} could not be downloaded intact ({last_problem})")
}

async fn fetch_bytes(client: &reqwest::Client, url: &str, limit: u64) -> Result<Vec<u8>> {
    let response = client.get(url).send().await.context("the download did not start")?;
    if !response.status().is_success() {
        bail!("the download answered {}", response.status());
    }
    if response.content_length().is_some_and(|length| length > limit) {
        bail!("the download is larger than the limit");
    }
    let bytes = response.bytes().await.context("the download was interrupted")?;
    if bytes.len() as u64 > limit {
        bail!("the download is larger than the limit");
    }
    Ok(bytes.to_vec())
}

/// Writes the update script into `dir` and returns its path. The script holds no values: the window passes
/// them as arguments when it starts the script.
pub fn write_apply_script(dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dir).context("cannot create the update folder")?;
    let path = dir.join(APPLY_SCRIPT_NAME);
    fs::write(&path, APPLY_SCRIPT).context("cannot write the update script")?;
    Ok(path)
}

/// What the update script needs. The paths are used as given.
pub struct ApplyArgs<'a> {
    /// Process id of the window. The script waits for it to close.
    pub window_pid: u32,
    /// The verified setup zip.
    pub zip: &'a Path,
    /// Folder that the zip is expanded into.
    pub stage: &'a Path,
    /// Folder that LADON is installed in. The installed window is started from here afterwards.
    pub install_dir: &'a Path,
    /// Log file of the script.
    pub log: &'a Path,
}

/// Starts the update script in a hidden PowerShell. The script runs after the window has closed, so the
/// window must close right after this returns.
#[cfg(windows)]
pub fn start_apply(script: &Path, args: &ApplyArgs<'_>) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new(windows_powershell())
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File"])
        .arg(script)
        .arg("-GuiPid")
        .arg(args.window_pid.to_string())
        .arg("-Zip")
        .arg(args.zip)
        .arg("-Stage")
        .arg(args.stage)
        .arg("-InstallDir")
        .arg(args.install_dir)
        .arg("-Log")
        .arg(args.log)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("cannot start the update")?;
    Ok(())
}

/// Windows PowerShell 5.1, by its full path. The installer is written for it, and the path does not depend on
/// which PowerShell the window was started from.
#[cfg(windows)]
fn windows_powershell() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"))
        .unwrap_or_else(|| PathBuf::from("powershell.exe"))
}

/// Installing an update needs Windows. Elsewhere the window reports that instead of starting anything.
#[cfg(not(windows))]
pub fn start_apply(_script: &Path, _args: &ApplyArgs<'_>) -> Result<()> {
    bail!("installing an update needs Windows")
}

/// The update script. It waits for the window to close, expands the verified zip, runs the silent installer,
/// and starts the installed window. Every step is logged, and a failure leaves the installed version in place.
const APPLY_SCRIPT: &str = r#"# LADON update: installs a verified update after the window has closed, then starts the installed window.
param(
  [Parameter(Mandatory = $true)][int]$GuiPid,
  [Parameter(Mandatory = $true)][string]$Zip,
  [Parameter(Mandatory = $true)][string]$Stage,
  [Parameter(Mandatory = $true)][string]$InstallDir,
  [Parameter(Mandatory = $true)][string]$Log
)
$ErrorActionPreference = 'Stop'
function Write-UpdateLog([string]$Text) {
  Add-Content -LiteralPath $Log -Encoding UTF8 -Value ((Get-Date -Format 's') + ' ' + $Text)
}
$gui = Join-Path $InstallDir 'ladon-gui.exe'
try {
  Write-UpdateLog "waiting for LADON (pid $GuiPid) to close"
  $old = Get-Process -Id $GuiPid -ErrorAction SilentlyContinue
  if ($old -and -not $old.WaitForExit(120000)) { throw 'LADON did not close within two minutes' }
  # Every window running from the install folder must close before any file is copied, or the copy fails halfway.
  $running = @(Get-Process -Name 'ladon-gui' -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $gui })
  foreach ($window in $running) { if (-not $window.WaitForExit(120000)) { throw 'LADON is still running from the install folder' } }
  if (Test-Path -LiteralPath $Stage) { Remove-Item -LiteralPath $Stage -Recurse -Force }
  # .NET reads the zip directly. The Expand-Archive cmdlet is not used: when PowerShell 7 modules are on the
  # module path it loads a version that does not run under Windows PowerShell.
  Add-Type -AssemblyName System.IO.Compression.FileSystem
  [System.IO.Compression.ZipFile]::ExtractToDirectory($Zip, $Stage)
  Write-UpdateLog 'installing'
  # The installer runs in Windows PowerShell 5.1 by its full path, hidden, and its output goes to the log.
  $shell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
  $output = Join-Path $Stage 'install-output.txt'
  $arguments = '-NoProfile -ExecutionPolicy Bypass -File "' + (Join-Path $Stage 'Install-LADON.ps1') + '" -Silent -PayloadDir "' + $Stage + '" -InstallDir "' + $InstallDir + '"'
  $installer = Start-Process -FilePath $shell -ArgumentList $arguments -Wait -PassThru -WindowStyle Hidden -RedirectStandardOutput $output -RedirectStandardError ($output + '.err')
  Get-Content -LiteralPath $output, ($output + '.err') -ErrorAction SilentlyContinue | Add-Content -LiteralPath $Log -Encoding UTF8
  if ($installer.ExitCode -ne 0) { throw "installer exited with $($installer.ExitCode)" }
  Write-UpdateLog 'installed'
} catch {
  Write-UpdateLog ('update failed: ' + $_.Exception.Message)
}
# Start the installed window only when none is open, so that a failed update does not open a second one.
$stillOpen = @(Get-Process -Name 'ladon-gui' -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $gui })
if ((Test-Path -LiteralPath $gui) -and $stillOpen.Count -eq 0) { Start-Process -FilePath $gui }
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> Asset {
        Asset { name: name.to_string(), url: format!("{DOWNLOAD_PREFIX}v/{name}"), size: 1, digest: None }
    }

    fn release(tag: &str, names: &[&str]) -> Release {
        Release { tag: tag.to_string(), version: Version::parse(tag).unwrap(), assets: names.iter().map(|n| asset(n)).collect() }
    }

    #[test]
    fn versions_read_with_or_without_the_v_and_refuse_suffixes() {
        assert_eq!(Version::parse("0.5.0"), Some(Version(0, 5, 0)));
        assert_eq!(Version::parse("v0.4.10"), Some(Version(0, 4, 10)));
        assert_eq!(Version::parse(" v1.0.2 "), Some(Version(1, 0, 2)));
        for text in ["", "v", "0.5", "0.5.0.1", "0.5.0-rc1", "0.5.0+build", "a.b.c", "1..2", "-1.0.0"] {
            assert_eq!(Version::parse(text), None, "{text:?} is not a release version");
        }
        assert!(Version(0, 10, 0) > Version(0, 9, 9), "numbers compare as numbers, not text");
        assert_eq!(Version(0, 5, 0).to_string(), "0.5.0");
    }

    #[test]
    fn release_list_skips_drafts_and_tags_that_are_not_versions() {
        let json = r#"[
          {"tag_name":"v0.5.0","draft":false,"prerelease":true,"assets":[
            {"name":"LADON-0.5.0-Setup.zip","browser_download_url":"https://github.com/UlyssesLeoLee/LADON/releases/download/v0.5.0/LADON-0.5.0-Setup.zip","size":10,"digest":"sha256:ab"}]},
          {"tag_name":"v0.6.0","draft":true,"assets":[]},
          {"tag_name":"nightly","draft":false,"assets":[]}
        ]"#;
        let releases = parse_releases(json).unwrap();
        assert_eq!(releases.len(), 1, "the draft and the non-version tag are left out: {releases:?}");
        assert_eq!(releases[0].version, Version(0, 5, 0));
        assert_eq!(releases[0].assets[0].digest.as_deref(), Some("sha256:ab"));
        assert!(parse_releases("not json").is_err());
    }

    #[test]
    fn newest_update_needs_a_newer_version_with_both_files() {
        let releases = vec![
            release("v0.4.0", &["LADON-0.4.0-Setup.zip", "SHA256SUMS-0.4.0.txt"]),
            release("v0.5.0", &["LADON-0.5.0-Setup.zip", "SHA256SUMS-0.5.0.txt", "LADON-0.5.0-x64.msi"]),
            release("v0.6.0", &["LADON-0.6.0-Setup.zip"]),
            release("v0.5.1", &["LADON-0.5.1-Setup.zip", "SHA256SUMS-0.5.1.txt"]),
        ];
        let found = newest_update(&releases, Version(0, 4, 0)).expect("0.5.1 is the newest complete release");
        assert_eq!(found.version, Version(0, 5, 1), "0.6.0 has no checksum file, so it is not offered");
        assert!(newest_update(&releases, Version(0, 5, 1)).is_none(), "an up-to-date window is offered nothing");
        assert!(newest_update(&releases, Version(0, 9, 0)).is_none());
    }

    #[test]
    fn checksum_lines_are_read_by_name() {
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sums = format!("{hash}  LADON-0.5.0-Setup.zip\n{}  LADON-0.5.0-x64.msi\n", hash.to_uppercase());
        assert_eq!(checksum_for(&sums, "LADON-0.5.0-Setup.zip").as_deref(), Some(hash));
        assert_eq!(checksum_for(&sums, "LADON-0.5.0-x64.msi").as_deref(), Some(hash), "upper case is normalised");
        assert_eq!(checksum_for(&format!("{hash} *LADON-0.5.0-Setup.zip"), "LADON-0.5.0-Setup.zip").as_deref(), Some(hash));
        assert_eq!(checksum_for(&sums, "LADON-0.4.0-Setup.zip"), None);
        assert_eq!(checksum_for("xyz  LADON-0.5.0-Setup.zip", "LADON-0.5.0-Setup.zip"), None, "not a hash");
    }

    #[test]
    fn sha256_matches_the_standard_vector() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(setup_zip_name(Version(0, 5, 0)), "LADON-0.5.0-Setup.zip");
        assert_eq!(sums_name(Version(0, 5, 0)), "SHA256SUMS-0.5.0.txt");
    }

    #[test]
    fn the_apply_script_takes_its_values_as_arguments() {
        assert!(APPLY_SCRIPT.contains("-Silent -PayloadDir"));
        assert!(APPLY_SCRIPT.contains("-InstallDir \"' + $InstallDir"));
        assert!(APPLY_SCRIPT.contains("WaitForExit(120000)"));
        assert!(APPLY_SCRIPT.contains("ExtractToDirectory"), "extraction uses .NET directly");
        assert!(!APPLY_SCRIPT.contains("Expand-Archive -"), "the cmdlet depends on the PowerShell modules on the path");
        assert!(APPLY_SCRIPT.contains("System32\\WindowsPowerShell\\v1.0\\powershell.exe"));
        assert!(!APPLY_SCRIPT.contains("C:\\"), "no fixed paths in the script");
        assert!(!APPLY_SCRIPT.contains("Invoke-Expression"));
    }
}
