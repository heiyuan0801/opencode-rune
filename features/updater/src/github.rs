//! Public WeiLai builds check the fork's stable.json through Rune's native
//! engine, but only open the matching GitHub asset in the user's browser.

use std::cmp::Ordering;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use rune_update::config::UpdaterConfig;
use rune_update::engine::UpdateEngine;
use rune_update::feed::{Feed, FeedOutcome, compare_semver};
use rune_update::machine::Target;
use rune_update::model::{Checksum, InstallKind, TargetArch, TargetOs, TargetPlatform};
use rune_update::platform::{Platform, Report};
use rune_update::store::UpdateStore;
use rune_update::transport::Transport;

const DOWNLOAD: &str = "https://github.com/heiyuan0801/opencode-rune/releases/download/";

#[cfg(target_os = "macos")]
const INSTALL_KIND: InstallKind = InstallKind::MacosApp;
#[cfg(windows)]
const INSTALL_KIND: InstallKind = InstallKind::WindowsBundle;

fn release_assets() -> [(&'static str, &'static str); 2] {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        [("macos-arm64-dmg", "macos-arm64.dmg"), ("macos-arm64", "macos-arm64.app.zip")]
    } else if cfg!(target_os = "macos") {
        [("macos-x64-dmg", "macos-x64.dmg"), ("macos-x64", "macos-x64.app.zip")]
    } else if cfg!(target_arch = "aarch64") {
        [("windows-arm64-setup", "windows-arm64-setup.exe"), ("windows-arm64", "windows-arm64.zip")]
    } else {
        [("windows-x64-setup", "windows-x64-setup.exe"), ("windows-x64", "windows-x64.zip")]
    }
}

/// Match the release workflow's exact URL shape. Date tags may have leading
/// zeroes even when Cargo's version and the manifest have been normalized.
fn asset_tag(url: &str) -> Option<&str> {
    let (tag, file) = url.strip_prefix(DOWNLOAD)?.split_once('/')?;
    if !tag.starts_with('v') || !tag.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-')) {
        return None;
    }
    let suffix = file.strip_prefix("WeiLai-")?.strip_prefix(tag)?.strip_prefix('-')?;
    release_assets().iter().any(|(_, expected)| suffix == *expected).then_some(tag)
}

pub(super) fn trusted_download(url: &str) -> bool {
    asset_tag(url).is_some() && browser_policy::is_safe_os_external_url(url)
}

pub(super) fn platform(
    exe: &Path,
    config: UpdaterConfig,
    feed: Arc<dyn Feed>,
    transport: Arc<dyn Transport>,
    store: Arc<dyn UpdateStore>,
) -> Option<Arc<dyn Platform>> {
    if crate::build_channel() == "local" { return None; }
    #[cfg(target_os = "macos")]
    {
        let app = rune_update::macos::bundle_root_from_exe(&exe.canonicalize().ok()?)?;
        let bundle = rune_update::macos::bundle_info(&app).ok()?;
        if (bundle.id != config.bundle_id && bundle.id != "ai.opencode.desktop")
            || rune_update::macos::updates_disabled_by_policy(&bundle.id)
        {
            return None;
        }
    }
    #[cfg(windows)]
    {
        if !exe.is_file() || rune_update::win_install::updates_disabled_by_policy(crate::windows::POLICY_KEY) {
            return None;
        }
    }
    let platform = TargetPlatform { os: TargetOs::current()?, arch: TargetArch::current()?, install: INSTALL_KIND };
    let engine = UpdateEngine::new(config, feed, transport, store);
    Some(Arc::new(Release { platform, engine }))
}

struct Release {
    platform: TargetPlatform,
    engine: UpdateEngine,
}

impl Platform for Release {
    fn version(&self) -> &str { &self.engine.config().current_version }

    fn check(&self) -> Result<Option<Target>, String> {
        let keys = release_assets().map(|(key, _)| key);
        let result = self.engine.check_feed_required(self.platform, &keys).map_err(|e| e.to_string())?;
        let FeedOutcome::Available(candidate) = result else { return Ok(None) };
        let version = candidate.offer.version;
        let asset = candidate.offer.payload.ok_or("Missing WeiLai release asset")?;
        if !matches!(asset.checksum, Checksum::Sha256(_)) || !trusted_download(&asset.url)
            || !asset_tag(&asset.url).is_some_and(|tag| compare_semver(tag, &version) == Some(Ordering::Equal))
        {
            return Err("Invalid WeiLai release asset".into());
        }
        match compare_semver(&version, self.version()) {
            Some(Ordering::Greater) => Ok(Some(Target::External { version, url: asset.url })),
            Some(_) => Ok(None),
            None => Err("Invalid WeiLai release version".into()),
        }
    }

    fn external(&self) -> bool { true }
    fn has_staged(&self) -> bool { false }
    fn stage(&self, _: Report<'_>) -> Result<(), String> { self.install() }
    fn install(&self) -> Result<(), String> { Err("Install WeiLai from the downloaded package.".into()) }
    fn cancel_in_flight(&self) { self.engine.cancel_in_flight(); }

    fn external_install(&self, url: &str) -> Result<(), String> {
        rune_update::platform::open_external_with_hooks(url, &crate::config::OpenCodeUpdateHooks, open_download)
    }

    fn external_install_system(&self, url: &str) -> Result<(), String> {
        open_download(url)
    }
}

// UpdaterService records harness opens via OpenCodeUpdateHooks before dispatch.
fn open_download(url: &str) -> Result<(), String> {
    if !trusted_download(url) { return Err("Invalid WeiLai release URL".into()); }
    #[cfg(target_os = "macos")]
    let mut opener = Command::new("/usr/bin/open");
    #[cfg(windows)]
    let mut opener = {
        use std::os::windows::process::CommandExt as _;
        let root = std::env::var_os("SystemRoot").filter(|s| !s.is_empty()).ok_or("Missing SystemRoot")?;
        let mut cmd = Command::new(Path::new(&root).join("System32").join("rundll32.exe"));
        cmd.arg("url.dll,FileProtocolHandler").creation_flags(0x0800_0000);
        cmd
    };
    let status = opener.arg(url).status().map_err(|e| e.to_string())?;
    if status.success() { Ok(()) } else { Err(format!("Could not open the download ({status})")) }
}
