//! Application update discovery, staging, and handoff to the updater process.
//!
//! The UI owns only the state machine. Network, archive validation, and
//! staging run on a worker thread; replacing the running application is handed
//! to `xrtranslate-updater` on desktop and the system package installer on Android.

use crate::client_settings::UpdateChannel;
use crossbeam_channel::{Receiver, TryRecvError, unbounded};
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, CONTENT_LENGTH, HeaderValue};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
#[cfg(not(target_os = "android"))]
use std::{io, process::Command};
use xrtranslate_config::Distribution;
use xrtranslate_download::{DownloadClient, DownloadSpec};

fn distribution() -> Option<Distribution> {
    Distribution::read(&crate::backend::project_root()).ok()
}

fn uses_setup() -> bool {
    cfg!(windows) && distribution() == Some(Distribution::Installer)
}

const RELEASES_URL: &str = "https://api.github.com/repos/NowLoadY/XRTranslate/releases";
const RELEASES_PAGE: &str = "https://github.com/NowLoadY/XRTranslate/releases";
const RELEASE_DOWNLOAD_BASE: &str = "https://github.com/NowLoadY/XRTranslate/releases/download/";
const USER_AGENT: &str = concat!("XRTranslate updater/", env!("CARGO_PKG_VERSION"));
const GITHUB_API_VERSION: &str = "2022-11-28";

#[derive(Clone, Debug)]
pub struct AppUpdateInfo {
    pub version: String,
    pub asset_name: String,
    pub size: u64,
}

#[derive(Clone, Debug, Default)]
pub enum AppUpdateState {
    #[default]
    Idle,
    Checking,
    Current,
    Available(AppUpdateInfo),
    Downloading {
        info: AppUpdateInfo,
        downloaded: u64,
        total: u64,
    },
    Ready(AppUpdateInfo),
    Installing,
    Failed(String),
}

impl AppUpdateState {
    #[must_use]
    pub const fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading { .. } | Self::Installing
        )
    }

    #[must_use]
    pub const fn is_prominent(&self) -> bool {
        matches!(
            self,
            Self::Available(_) | Self::Downloading { .. } | Self::Ready(_) | Self::Installing
        )
    }
}

#[derive(Clone, Debug)]
pub struct PreparedUpdate {
    source: PathBuf,
    #[cfg(not(target_os = "android"))]
    project_root: PathBuf,
    #[cfg(not(target_os = "android"))]
    updater_entrypoint: Option<String>,
    info: AppUpdateInfo,
}

#[cfg(not(target_os = "android"))]
#[derive(Debug)]
pub enum AppUpdateInstall {
    Portable {
        updater: PathBuf,
        source: PathBuf,
        target: PathBuf,
    },
    Setup {
        installer: PathBuf,
        target: PathBuf,
    },
}

#[derive(Debug)]
enum Event {
    Checked(Result<Option<ReleaseAsset>, String>),
    Downloading { downloaded: u64, total: u64 },
    Prepared(Result<PreparedUpdate, String>),
}

#[derive(Default)]
pub struct AppUpdateManager {
    state: AppUpdateState,
    events: Option<Receiver<Event>>,
    available: Option<ReleaseAsset>,
    prepared: Option<PreparedUpdate>,
    proxy_url: Option<String>,
    channel: UpdateChannel,
}

impl AppUpdateManager {
    pub fn is_supported() -> bool {
        cfg!(any(
            target_os = "windows",
            target_os = "linux",
            target_os = "android"
        )) && matches!(
            distribution(),
            Some(Distribution::Portable | Distribution::Installer)
        )
    }

    pub fn set_proxy_url(&mut self, proxy_url: &str) {
        self.proxy_url = (!proxy_url.trim().is_empty()).then(|| proxy_url.trim().to_owned());
    }
    pub fn set_channel(&mut self, channel: UpdateChannel) {
        if self.channel != channel {
            self.events = None;
            self.channel = channel;
            self.state = AppUpdateState::Idle;
            self.available = None;
            self.prepared = None;
        }
    }
    #[must_use]
    pub fn state(&self) -> &AppUpdateState {
        &self.state
    }

    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.state.is_busy()
    }

    pub fn cleanup_completed(&self, project_root: PathBuf) {
        let Ok(current) = parse_version(crate::version::APP_VERSION) else {
            return;
        };
        let _ = thread::Builder::new()
            .name("app-update-cleanup".into())
            .spawn(move || {
                cleanup_completed_updates(&project_root, &current);
            });
    }

    pub fn check(&mut self) -> Result<(), String> {
        if !Self::is_supported() || self.is_busy() {
            return Ok(());
        }
        let (sender, receiver) = unbounded();
        let proxy_url = self.proxy_url.clone();
        let channel = self.channel;
        thread::Builder::new()
            .name("app-update-checker".into())
            .spawn(move || {
                let result = run_async(|| check_latest_release(proxy_url.as_deref(), channel));
                let _ = sender.send(Event::Checked(result));
            })
            .map_err(|error| format!("Cannot start update checker: {error}"))?;
        self.state = AppUpdateState::Checking;
        self.events = Some(receiver);
        Ok(())
    }

    pub fn download(&mut self, project_root: PathBuf) -> Result<(), String> {
        if !Self::is_supported() {
            return Err("Updates are managed by the installation platform.".into());
        }
        if self.is_busy() {
            return Ok(());
        }
        let asset = self
            .available
            .clone()
            .ok_or("Check for updates before downloading.")?;
        let info = asset.info();
        let (sender, receiver) = unbounded();
        let proxy_url = self.proxy_url.clone();
        thread::Builder::new()
            .name("app-update-downloader".into())
            .spawn(move || {
                let progress = sender.clone();
                let result = run_async(|| {
                    download_and_stage(project_root, asset, progress, proxy_url.as_deref())
                });
                let _ = sender.send(Event::Prepared(result));
            })
            .map_err(|error| format!("Cannot start update download: {error}"))?;
        self.state = AppUpdateState::Downloading {
            downloaded: 0,
            total: info.size,
            info,
        };
        self.events = Some(receiver);
        Ok(())
    }

    #[cfg(not(target_os = "android"))]
    pub fn begin_install(&mut self) -> Result<AppUpdateInstall, String> {
        if !Self::is_supported() {
            return Err("Updates are managed by the installation platform.".into());
        }
        if self.is_busy() {
            return Err("An update task is already running.".into());
        }
        let prepared = self
            .prepared
            .clone()
            .ok_or("Download the update before installing.")?;
        let Some(entrypoint) = &prepared.updater_entrypoint else {
            if !prepared.source.is_file() {
                return Err("The downloaded installer is missing.".into());
            }
            self.state = AppUpdateState::Installing;
            return Ok(AppUpdateInstall::Setup {
                installer: prepared.source,
                target: prepared.project_root,
            });
        };
        let updater = prepared.source.join(entrypoint);
        if !updater.is_file() {
            return Err("The update installer is missing from the downloaded package.".into());
        }
        self.state = AppUpdateState::Installing;
        Ok(AppUpdateInstall::Portable {
            updater,
            source: prepared.source,
            target: prepared.project_root,
        })
    }

    #[cfg(target_os = "android")]
    pub fn begin_install(&mut self) -> Result<(), String> {
        if self.is_busy() {
            return Err("An update task is already running.".into());
        }
        let prepared = self
            .prepared
            .as_ref()
            .ok_or("Download the update before installing.")?;
        crate::android::request_update_install(&prepared.source)?;
        self.state = AppUpdateState::Installing;
        Ok(())
    }

    pub fn poll(&mut self) {
        #[cfg(target_os = "android")]
        if let Some(result) = crate::android::take_update_install_result() {
            self.state = match result {
                Ok(()) => self
                    .prepared
                    .as_ref()
                    .map_or(AppUpdateState::Idle, |prepared| {
                        AppUpdateState::Ready(prepared.info.clone())
                    }),
                Err(error) => AppUpdateState::Failed(error),
            };
        }
        let Some(events) = &self.events else {
            return;
        };
        let mut finished = false;
        loop {
            match events.try_recv() {
                Ok(Event::Checked(result)) => {
                    match result {
                        Ok(Some(asset)) => {
                            self.state = AppUpdateState::Available(asset.info());
                            self.available = Some(asset);
                            self.prepared = None;
                        }
                        Ok(None) => {
                            self.state = AppUpdateState::Current;
                            self.available = None;
                            self.prepared = None;
                        }
                        Err(error) => self.state = AppUpdateState::Failed(error),
                    }
                    finished = true;
                    break;
                }
                Ok(Event::Downloading { downloaded, total }) => {
                    if let AppUpdateState::Downloading { info, .. } = &self.state {
                        self.state = AppUpdateState::Downloading {
                            info: info.clone(),
                            downloaded,
                            total,
                        };
                    }
                }
                Ok(Event::Prepared(result)) => {
                    match result {
                        Ok(prepared) => {
                            self.state = AppUpdateState::Ready(prepared.info.clone());
                            self.prepared = Some(prepared);
                        }
                        Err(error) => self.state = AppUpdateState::Failed(error),
                    }
                    finished = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.state =
                        AppUpdateState::Failed("The update worker stopped unexpectedly.".into());
                    finished = true;
                    break;
                }
            }
        }
        if finished {
            self.events = None;
        }
    }
}

#[derive(Clone, Debug)]
struct ReleaseAsset {
    version: String,
    name: String,
    download_url: String,
    size: u64,
}

impl ReleaseAsset {
    fn info(&self) -> AppUpdateInfo {
        AppUpdateInfo {
            version: self.version.clone(),
            asset_name: self.name.clone(),
            size: self.size,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    assets: Vec<GitHubAsset>,
}

#[derive(Clone, Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

async fn check_latest_release(
    proxy_url: Option<&str>,
    channel: UpdateChannel,
) -> Result<Option<ReleaseAsset>, String> {
    if !AppUpdateManager::is_supported() {
        return Err("Updates are not supported on this platform.".into());
    }
    let client = http_client(proxy_url)?;
    match fetch_releases(&client).await {
        Ok(releases) => release_asset_from_catalogue(releases, channel),
        Err(api_error) => {
            fallback_catalogue_asset(&client, channel)
                .await
                .map_err(|fallback_error| {
                    format!(
                        "Cannot check for updates: GitHub API failed ({api_error}); \
                     release page fallback failed ({fallback_error})."
                    )
                })
        }
    }
}

async fn fetch_releases(client: &reqwest::Client) -> Result<Vec<GitHubRelease>, String> {
    let mut releases = Vec::new();
    for page in 1.. {
        let batch: Vec<GitHubRelease> =
            fetch_github_json(client, &format!("{RELEASES_URL}?per_page=100&page={page}")).await?;
        let complete = batch.len() < 100;
        releases.extend(batch);
        if complete {
            break;
        }
    }
    Ok(releases)
}

fn release_asset_from_catalogue(
    releases: Vec<GitHubRelease>,
    channel: UpdateChannel,
) -> Result<Option<ReleaseAsset>, String> {
    let current = parse_version(crate::version::APP_VERSION)?;
    Ok(releases
        .into_iter()
        .filter(|release| !release.draft)
        .filter_map(|release| {
            let version = parse_version(&release.tag_name).ok()?;
            if version <= current
                || (channel == UpdateChannel::Stable
                    && (release.prerelease || !version.pre.is_empty()))
            {
                return None;
            }
            let asset = select_release_asset(&release.assets, &version.to_string())?;
            Some((version, asset.clone()))
        })
        .max_by(|(left, _), (right, _)| left.cmp(right))
        .map(|(version, asset)| ReleaseAsset {
            version: version.to_string(),
            name: asset.name,
            download_url: asset.browser_download_url,
            size: asset.size,
        }))
}

async fn fallback_catalogue_asset(
    client: &reqwest::Client,
    channel: UpdateChannel,
) -> Result<Option<ReleaseAsset>, String> {
    let mut tags = Vec::new();
    for page in 1.. {
        let html = client
            .get(format!("{RELEASES_PAGE}?page={page}"))
            .send()
            .await
            .map_err(|error| error.to_string())?
            .error_for_status()
            .map_err(|error| error.to_string())?
            .text()
            .await
            .map_err(|error| error.to_string())?;
        let page_tags = release_tags_from_html(&html);
        if page_tags.is_empty() {
            return Err("The release page did not list any release versions.".into());
        }
        tags.extend(page_tags);
        if !html.contains("rel=\"next\"") {
            break;
        }
    }
    let current = parse_version(crate::version::APP_VERSION)?;
    let mut candidates = tags
        .into_iter()
        .filter_map(|tag| parse_version(&tag).ok().map(|version| (version, tag)))
        .filter(|(version, _)| {
            version > &current && (channel == UpdateChannel::Beta || version.pre.is_empty())
        })
        .collect::<Vec<_>>();
    candidates.sort_unstable_by(|(left, _), (right, _)| right.cmp(left));
    for (version, tag) in candidates {
        if let Some(asset) = fallback_release_asset(client, &tag, &version.to_string()).await? {
            return Ok(Some(asset));
        }
    }
    Ok(None)
}

fn release_tags_from_html(html: &str) -> Vec<String> {
    const MARKER: &str = "/releases/tag/";
    let mut tags = Vec::new();
    let mut remaining = html;
    while let Some(index) = remaining.find(MARKER) {
        remaining = &remaining[index + MARKER.len()..];
        let end = remaining
            .find(['\"', '\'', '<', '?', '#'])
            .unwrap_or(remaining.len());
        let tag = &remaining[..end];
        if !tag.is_empty() && !tags.iter().any(|existing| existing == tag) {
            tags.push(tag.to_owned());
        }
        remaining = &remaining[end..];
    }
    tags
}

async fn fetch_github_json<T: DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
) -> Result<T, String> {
    let response = client
        .get(url)
        .header(ACCEPT, "application/vnd.github+json")
        .header(
            "X-GitHub-Api-Version",
            HeaderValue::from_static(GITHUB_API_VERSION),
        )
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(github_status_error(&response));
    }
    response
        .json::<T>()
        .await
        .map_err(|error| error.to_string())
}

fn github_status_error(response: &reqwest::Response) -> String {
    let status = response.status();
    let remaining = response
        .headers()
        .get("x-ratelimit-remaining")
        .and_then(|value| value.to_str().ok());
    let reset = response
        .headers()
        .get("x-ratelimit-reset")
        .and_then(|value| value.to_str().ok());
    if status == reqwest::StatusCode::FORBIDDEN && remaining == Some("0") {
        return reset.map_or_else(
            || "GitHub API rate limit exceeded".into(),
            |reset| format!("GitHub API rate limit exceeded; reset timestamp: {reset}"),
        );
    }
    format!("HTTP {status}")
}

async fn fallback_release_asset(
    client: &reqwest::Client,
    tag: &str,
    version: &str,
) -> Result<Option<ReleaseAsset>, String> {
    for name in release_asset_names(version) {
        if let Some(asset) = probe_release_asset(client, tag, version, name).await? {
            return Ok(Some(asset));
        }
    }
    Ok(None)
}

async fn probe_release_asset(
    client: &reqwest::Client,
    tag: &str,
    version: &str,
    name: String,
) -> Result<Option<ReleaseAsset>, String> {
    let mut download_url = reqwest::Url::parse(RELEASE_DOWNLOAD_BASE)
        .map_err(|error| format!("invalid release URL: {error}"))?;
    download_url
        .path_segments_mut()
        .map_err(|_| "invalid release URL".to_string())?
        .pop_if_empty()
        .push(tag)
        .push(&name);
    let response = client
        .head(download_url.clone())
        .header(ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let response = response
        .error_for_status()
        .map_err(|error| error.to_string())?;
    let size = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
        .filter(|size| *size > 0)
        .ok_or("release server did not report the package size")?;
    Ok(Some(ReleaseAsset {
        version: version.to_owned(),
        name,
        download_url: download_url.into(),
        size,
    }))
}

fn release_asset_names(version: &str) -> Vec<String> {
    if cfg!(target_os = "windows") {
        let mut names = vec![format!("XRTranslate-v{version}-win-x64-setup.exe")];
        if !uses_setup() {
            names.push(format!("XRTranslate-v{version}-win-x64.zip"));
        }
        names
    } else if cfg!(target_os = "android") {
        vec![
            format!(
                "XRTranslate-v{version}-android-{}.apk",
                android_architecture()
            ),
            format!("XRTranslate-v{version}-android-universal.apk"),
        ]
    } else {
        vec![format!("XRTranslate-v{version}-linux-x64.zip")]
    }
}

fn android_architecture() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    }
}

async fn download_and_stage(
    project_root: PathBuf,
    asset: ReleaseAsset,
    sender: crossbeam_channel::Sender<Event>,
    proxy_url: Option<&str>,
) -> Result<PreparedUpdate, String> {
    if !asset.download_url.starts_with("https://") {
        return Err("The update download URL is not secure.".into());
    }
    if asset.size == 0 {
        return Err("The update package is empty.".into());
    }
    let updates_root = xrtranslate_config::data_root(&project_root)
        .join("runtime")
        .join("updates");
    let download_dir = updates_root.join("downloads");
    fs::create_dir_all(&download_dir)
        .map_err(|error| format!("Cannot create update download folder: {error}"))?;

    if Path::new(&asset.name)
        .file_name()
        .and_then(|name| name.to_str())
        != Some(&asset.name)
        || asset.name.contains(['/', '\\'])
    {
        return Err("The update package name is invalid.".into());
    }
    prune_other_update_artifacts(&updates_root, &asset.name, &asset.version);
    let archive = download_dir.join(&asset.name);
    let client = DownloadClient::with_proxy(USER_AGENT, proxy_url)
        .map_err(|error| format!("Cannot initialize update download: {error}"))?;
    let spec = DownloadSpec::new(&asset.name, &asset.download_url, asset.size);
    client
        .download_to(spec, &archive, |progress| {
            let _ = sender.send(Event::Downloading {
                downloaded: progress.downloaded_bytes,
                total: progress.total_bytes,
            });
        })
        .await
        .map_err(|error| format!("Cannot download update: {error}"))?;

    #[cfg(target_os = "android")]
    {
        crate::android::validate_update(&archive, &asset.version)?;
        Ok(PreparedUpdate {
            source: archive,
            info: asset.info(),
        })
    }
    #[cfg(not(target_os = "android"))]
    {
        if cfg!(windows)
            && asset
                .name
                .eq_ignore_ascii_case(&format!("XRTranslate-v{}-win-x64-setup.exe", asset.version))
        {
            return Ok(PreparedUpdate {
                source: archive,
                project_root,
                updater_entrypoint: None,
                info: asset.info(),
            });
        }
        let payload = updates_root.join(format!(
            "v{}-staging/payload",
            safe_path_segment(&asset.version)
        ));
        reset_directory(&payload)?;
        extract_zip(&archive, &payload)?;
        let source = release_source_directory(&payload, &archive)?;
        let updater_entrypoint = validate_staged_release(&source, &archive)?;
        let _ = fs::remove_file(&archive);
        let _ = fs::remove_dir(&download_dir);
        Ok(PreparedUpdate {
            source,
            project_root,
            updater_entrypoint: Some(updater_entrypoint),
            info: asset.info(),
        })
    }
}

#[cfg(not(target_os = "android"))]
fn extract_zip(archive: &Path, destination: &Path) -> Result<(), String> {
    let result = (|| -> Result<(), crate::runtime_install::ArchiveReadError> {
        let file = fs::File::open(archive).map_err(|error| {
            format!("Cannot open update package {}: {error}", archive.display())
        })?;
        let mut zip = zip::ZipArchive::new(file)
            .map_err(|error| crate::runtime_install::zip_read_error(archive, error))?;
        for index in 0..zip.len() {
            let mut entry = zip
                .by_index(index)
                .map_err(|error| crate::runtime_install::zip_read_error(archive, error))?;
            let Some(name) = entry.enclosed_name() else {
                continue;
            };
            let output = destination.join(name);
            if entry.is_dir() {
                fs::create_dir_all(&output)
                    .map_err(|error| format!("Cannot create {}: {error}", output.display()))?;
                continue;
            }
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("Cannot create {}: {error}", parent.display()))?;
            }
            let mut file = fs::File::create(&output)
                .map_err(|error| format!("Cannot create {}: {error}", output.display()))?;
            io::copy(&mut entry, &mut file)
                .map_err(|error| crate::runtime_install::archive_read_error(archive, error))?;
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&output, fs::Permissions::from_mode(mode)).map_err(
                    |error| format!("Cannot set permissions on {}: {error}", output.display()),
                )?;
            }
        }
        Ok(())
    })();
    result.map_err(|error| error.finish(archive))
}

#[cfg(not(target_os = "android"))]
fn release_source_directory(payload: &Path, archive: &Path) -> Result<PathBuf, String> {
    let has_manifest =
        |directory: &Path| match fs::metadata(directory.join("release-manifest.json")) {
            Ok(metadata) => Ok(metadata.is_file()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(format!("Cannot inspect update manifest: {error}")),
        };
    if has_manifest(payload)? {
        return Ok(payload.to_path_buf());
    }
    let mut release_roots = Vec::new();
    for entry in
        fs::read_dir(payload).map_err(|error| format!("Cannot inspect update package: {error}"))?
    {
        let path = entry
            .map_err(|error| format!("Cannot inspect update package: {error}"))?
            .path();
        if path.is_dir() && has_manifest(&path)? {
            release_roots.push(path);
        }
    }
    match release_roots.as_slice() {
        [root] => Ok(root.clone()),
        _ => Err(crate::runtime_install::archive_content_error(
            archive,
            "The update package does not contain a valid XRTranslate release.".into(),
        )),
    }
}

#[cfg(not(target_os = "android"))]
fn validate_staged_release(source: &Path, archive: &Path) -> Result<String, String> {
    let manifest_path = source.join("release-manifest.json");
    let manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&manifest_path).map_err(|error| {
            crate::runtime_install::archive_read_error(archive, error).finish(archive)
        })?)
        .map_err(|error| {
            crate::runtime_install::archive_content_error(
                archive,
                format!("Invalid release manifest: {error}"),
            )
        })?;
    if manifest["python"].as_bool() != Some(false) {
        return Err(crate::runtime_install::archive_content_error(
            archive,
            "The selected release package is not supported by this client.".into(),
        ));
    }
    let Some(client) = manifest
        .pointer("/entrypoints/client")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
    else {
        return Err(crate::runtime_install::archive_content_error(
            archive,
            "The update package is missing the application entrypoint.".into(),
        ));
    };
    let Some(updater) = manifest
        .pointer("/entrypoints/updater")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
    else {
        return Err(crate::runtime_install::archive_content_error(
            archive,
            "The update package is missing the update helper.".into(),
        ));
    };
    for entrypoint in [client, updater] {
        match fs::metadata(source.join(entrypoint)) {
            Ok(metadata) if metadata.is_file() && metadata.len() > 0 => {}
            Ok(_) => {
                return Err(crate::runtime_install::archive_content_error(
                    archive,
                    "The update package has an empty or invalid entrypoint.".into(),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(crate::runtime_install::archive_content_error(
                    archive,
                    "The update package is incomplete.".into(),
                ));
            }
            Err(error) => return Err(format!("Cannot inspect update entrypoint: {error}")),
        }
    }
    Ok(updater.to_owned())
}

#[cfg(not(target_os = "android"))]
pub fn spawn_updater(install: AppUpdateInstall) -> Result<(), String> {
    let mut command = match install {
        AppUpdateInstall::Setup { installer, target } => {
            let mut command = Command::new(installer);
            command.args(["/SP-", "/NORESTART"]);
            // Packaged copies upgrade in place; source checkouts use normal setup.
            if target.join("release-manifest.json").is_file()
                && !target.join("Cargo.toml").is_file()
            {
                command.arg(format!("/DIR={}", target.display()));
            }
            command
        }
        AppUpdateInstall::Portable {
            updater,
            source,
            target,
        } => {
            let mut command = Command::new(updater);
            command
                .arg("--source")
                .arg(source)
                .arg("--target")
                .arg(&target)
                .arg("--current-pid")
                .arg(std::process::id().to_string())
                .arg("--restart")
                .current_dir(target);
            crate::child_process::hide_console(&mut command);
            command
        }
    };
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Cannot start update installer: {error}"))
}

fn select_release_asset<'a>(assets: &'a [GitHubAsset], version: &str) -> Option<&'a GitHubAsset> {
    release_asset_names(version).iter().find_map(|name| {
        assets
            .iter()
            .find(|asset| asset.name.eq_ignore_ascii_case(name))
    })
}

fn parse_version(value: &str) -> Result<semver::Version, String> {
    let mut version = semver::Version::parse(value.trim().trim_start_matches(['v', 'V']))
        .map_err(|error| format!("Invalid release version {value:?}: {error}"))?;
    if !version.pre.is_empty()
        && version
            .pre
            .as_str()
            .strip_prefix("beta.")
            .and_then(|n| n.parse::<u64>().ok())
            .is_none()
    {
        return Err(format!("Unsupported release version {value:?}"));
    }
    version.build = semver::BuildMetadata::EMPTY;
    Ok(version)
}

fn http_client(proxy_url: Option<&str>) -> Result<reqwest::Client, String> {
    let mut builder = xrtranslate_download::client_builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(45));
    if let Some(proxy_url) = proxy_url.filter(|url| !url.trim().is_empty()) {
        builder = builder.proxy(
            reqwest::Proxy::all(proxy_url)
                .map_err(|error| format!("Cannot configure download proxy: {error}"))?,
        );
    }
    builder
        .build()
        .map_err(|error| format!("Cannot create update client: {error}"))
}

fn run_async<F, Fut, T>(task: F) -> Result<T, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("Cannot initialize update worker: {error}"))?
        .block_on(task())
}

#[cfg(not(target_os = "android"))]
fn reset_directory(path: &Path) -> Result<(), String> {
    if path.exists() {
        fs::remove_dir_all(path)
            .map_err(|error| format!("Cannot reset {}: {error}", path.display()))?;
    }
    fs::create_dir_all(path).map_err(|error| format!("Cannot create {}: {error}", path.display()))
}

fn safe_path_segment(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .collect()
}

fn cleanup_completed_updates(project_root: &Path, current: &semver::Version) {
    let data_updates = xrtranslate_config::data_root(project_root)
        .join("runtime")
        .join("updates");
    cleanup_updates_directory(&data_updates, current);
    let local_updates = project_root.join("runtime").join("updates");
    if local_updates != data_updates {
        cleanup_updates_directory(&local_updates, current);
    }
}

fn cleanup_updates_directory(updates_root: &Path, current: &semver::Version) {
    if !updates_root.is_dir() {
        return;
    }
    let download_dir = updates_root.join("downloads");
    if let Ok(entries) = fs::read_dir(&download_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let should_remove = version_from_update_filename(&name)
                .map_or(true, |version| &version <= current);
            if should_remove {
                remove_update_entry_with_retry(&path);
            }
        }
        let _ = fs::remove_dir(&download_dir);
    }
    if let Ok(entries) = fs::read_dir(updates_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some(version_segment) =
                name.strip_prefix('v').and_then(|rest| rest.strip_suffix("-staging"))
            {
                let should_remove = parse_version(version_segment)
                    .map_or(true, |version| &version <= current);
                if should_remove {
                    remove_update_entry_with_retry(&path);
                }
            }
        }
    }
    let _ = fs::remove_dir(updates_root);
}

fn prune_other_update_artifacts(updates_root: &Path, active_asset_name: &str, active_version: &str) {
    let active_partial = format!("{active_asset_name}.part");
    let download_dir = updates_root.join("downloads");
    if let Ok(entries) = fs::read_dir(&download_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name != active_asset_name && name != active_partial {
                remove_update_entry_with_retry(&entry.path());
            }
        }
    }
    let active_staging = format!("v{}-staging", safe_path_segment(active_version));
    if let Ok(entries) = fs::read_dir(updates_root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('v') && name.ends_with("-staging") && name != active_staging {
                remove_update_entry_with_retry(&entry.path());
            }
        }
    }
}

fn version_from_update_filename(filename: &str) -> Option<semver::Version> {
    let base = filename
        .strip_suffix(".part")
        .or_else(|| filename.strip_suffix(".PART"))
        .unwrap_or(filename);
    let prefix = "xrtranslate-v";
    if base.len() <= prefix.len() || !base[..prefix.len()].eq_ignore_ascii_case(prefix) {
        return None;
    }
    let rest = &base[prefix.len()..];
    for suffix in [
        "-win-x64-setup.exe",
        "-win-x64.zip",
        "-linux-x64.zip",
        "-android-arm64.apk",
        "-android-x64.apk",
        "-android-universal.apk",
    ] {
        if rest.len() > suffix.len()
            && rest[rest.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
        {
            return parse_version(&rest[..rest.len() - suffix.len()]).ok();
        }
    }
    None
}

fn remove_update_entry_with_retry(path: &Path) {
    for attempt in 0..8 {
        let result = match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
            Ok(_) => fs::remove_file(path),
            Err(_) => return,
        };
        match result {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if attempt < 7 => thread::sleep(Duration::from_millis(250)),
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_versions_keep_numeric_beta_order_and_ignore_build_metadata() {
        assert!(parse_version("v1.0.0-beta.2").unwrap() < parse_version("1.0.0-beta.10").unwrap());
        assert!(parse_version("1.0.0-beta.10").unwrap() < parse_version("1.0.0").unwrap());
        assert_eq!(
            parse_version("V1.0.0+build.1").unwrap(),
            parse_version("1.0.0").unwrap()
        );
        assert!(parse_version("1.0.0-alpha.1").is_err());
    }

    #[test]
    fn completed_and_older_update_artifacts_are_cleaned_while_newer_stays() {
        let root = tempfile::tempdir().unwrap();
        let updates = root.path().join("runtime/updates");
        let downloads = updates.join("downloads");
        fs::create_dir_all(&downloads).unwrap();
        fs::write(
            downloads.join("XRTranslate-v0.4.7-win-x64-setup.exe"),
            b"old setup",
        )
        .unwrap();
        fs::write(
            downloads.join("XRTranslate-v0.4.8-linux-x64.zip.part"),
            b"current partial",
        )
        .unwrap();
        fs::write(
            downloads.join("XRTranslate-v0.4.9-beta.1-linux-x64.zip"),
            b"newer staged download",
        )
        .unwrap();
        fs::create_dir_all(updates.join("v0.4.8-staging/payload")).unwrap();
        fs::write(updates.join("v0.4.8-staging/payload/XRTranslate"), b"bin").unwrap();
        fs::create_dir_all(updates.join("v0.4.9-beta.1-staging/payload")).unwrap();

        let current = parse_version("0.4.8").unwrap();
        cleanup_updates_directory(&updates, &current);

        assert!(!downloads.join("XRTranslate-v0.4.7-win-x64-setup.exe").exists());
        assert!(!downloads.join("XRTranslate-v0.4.8-linux-x64.zip.part").exists());
        assert!(!updates.join("v0.4.8-staging").exists());
        assert!(downloads.join("XRTranslate-v0.4.9-beta.1-linux-x64.zip").is_file());
        assert!(updates.join("v0.4.9-beta.1-staging").is_dir());

        let newer = parse_version("0.4.9").unwrap();
        cleanup_updates_directory(&updates, &newer);
        assert!(!updates.exists());
    }

    #[test]
    #[cfg(windows)]
    fn windows_prefers_setup_and_accepts_setup_only_releases() {
        let assets = |version: &str, suffixes: &[&str]| {
            suffixes
                .iter()
                .map(|suffix| GitHubAsset {
                    name: format!("XRTranslate-v{version}-win-x64{suffix}"),
                    browser_download_url: "https://example.com/package".into(),
                    size: 100,
                })
                .collect::<Vec<_>>()
        };
        let both = assets("9999.0.0", &[".zip", "-setup.exe"]);
        assert!(
            select_release_asset(&both, "9999.0.0")
                .unwrap()
                .name
                .ends_with("-setup.exe")
        );
        assert!(select_release_asset(&both, "9999.0.1").is_none());
        let releases = [
            ("9999.0.0", both),
            ("9999.0.1", assets("9999.0.1", &["-setup.exe"])),
        ]
        .into_iter()
        .map(|(version, assets)| GitHubRelease {
            tag_name: format!("v{version}"),
            draft: false,
            prerelease: false,
            assets,
        })
        .collect();
        assert_eq!(
            release_asset_from_catalogue(releases, UpdateChannel::Stable)
                .unwrap()
                .unwrap()
                .version,
            "9999.0.1"
        );
    }
}
