//! WeiLai's GitHub Releases manifest and update decision rules.

use std::cmp::Ordering;

use serde_json::Value;

/// Builds an error message out of line, so the happy path keeps only a call on its error edges.
#[cold]
#[inline(never)]
fn fail(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub const DEFAULT_SERVICE_URL: &str = "https://github.com/heiyuan0801/opencode-rune/releases/latest/download";
pub const GITHUB_REPO: &str = "heiyuan0801/opencode-rune";
pub const RELEASES_PAGE_URL: &str = "https://github.com/heiyuan0801/opencode-rune/releases/latest";
pub const APP_NAME: &str = "weilai";
pub const ARTIFACT_NAME: &str = "desktop";
pub const TARGET_MACOS_ARM64: &str = "macos-arm64";
pub const PATCH_FORMAT_OCPATCH_V1: &str = "ocpatch-v1";

/// Archive format of an update target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    TarZst,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub from_sha256: String,
    pub from_version: Option<String>,
    pub format: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub url: String,
    pub size: u64,
    pub sha256: String,
    pub format: ArchiveFormat,
    pub patches: Vec<Patch>,
}

impl Target {
    /// Selects a supported binary delta patch for the currently installed build.
    ///
    /// Prefers an exact `from_sha256` match when the installed archive digest is recorded; if no
    /// patch matches by SHA-256 (fresh DMG/setup install without `rune.installedRelease`, or
    /// transitioning from a legacy `.zip` install to a `-zst` target), falls back to matching
    /// `from_version`. Safety never depends on this hint: every patched file is SHA-256 verified
    /// and the reconstructed bundle passes full OS code-signature and version verification,
    /// falling back to the full archive on any mismatch.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    pub fn select_patch(&self, installed_sha256: Option<&str>, running_version: &str) -> Option<&Patch> {
        let eligible = |p: &&Patch| p.format == PATCH_FORMAT_OCPATCH_V1 && p.size > 0 && p.size < self.size;
        if let Some(sha) = installed_sha256.filter(|s| !s.is_empty())
            && let Some(patch) = self.patches.iter().find(|p| eligible(p) && p.from_sha256.eq_ignore_ascii_case(sha))
        {
            return Some(patch);
        }
        self.patches
            .iter()
            .find(|p| eligible(p) && p.from_version.as_deref() == Some(running_version))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub notes_url: Option<String>,
    pub rollout_percent: u8,
    pub required: bool,
    pub target: Option<Target>,
    /// Secondary target for the same release (e.g. legacy `.zip` alongside `.tar.zst`) used for
    /// runtime fallback if the primary target fails to download, unpack, or verify.
    pub fallback: Option<Target>,
    /// SHA-256 digests of fallback targets for the same release (e.g. legacy `.zip` alongside
    /// `.tar.zst`) so an install already running this release from another archive format is
    /// recognized as up to date.
    pub alternate_sha256s: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub app: String,
    pub artifact: String,
    pub channel: String,
    pub sequence: u64,
    pub release: Release,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    UpToDate,
    NoTarget,
    RolloutDeferred { version: String },
    Install { version: String, target: Target, fallback: Option<Target> },
}

pub fn manifest_url(service_base: &str, channel: &str) -> String {
    let base = service_base.trim_end_matches('/');
    if base.ends_with(".json") { base.to_owned() } else { format!("{base}/{channel}.json") }
}

/// Resolves a manifest target URL (typically `/release/<app>/files/<sha256>/<name>`) against the
/// origin of `manifest_url`, refusing non-HTTPS URLs (except loopback `http://` in debug builds).
pub fn resolve_target_url(manifest_url: &str, target_url: &str) -> Result<String, String> {
    if !super::feed::allowed_update_url(manifest_url) {
        return Err(fail(format_args!("refusing insecure manifest URL: {manifest_url}")));
    }
    if target_url.starts_with("https://") || target_url.starts_with("http://") {
        if !super::feed::allowed_update_url(target_url) {
            return Err(fail(format_args!("refusing insecure target URL: {target_url}")));
        }
        return Ok(target_url.to_owned());
    }
    if !target_url.starts_with('/') || target_url.starts_with("//") {
        return Err(fail(format_args!("unexpected relative target URL: {target_url}")));
    }
    let (scheme, rest) = manifest_url
        .split_once("://")
        .ok_or_else(|| fail(format_args!("invalid manifest URL: {manifest_url}")))?;
    let host = rest
        .split('/')
        .next()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| fail(format_args!("missing host in manifest URL: {manifest_url}")))?;
    let resolved = format!("{scheme}://{host}{target_url}");
    if !super::feed::allowed_update_url(&resolved) {
        return Err(fail(format_args!("refusing insecure target URL: {resolved}")));
    }
    Ok(resolved)
}

fn archive_format(target_name: &str, url: &str) -> ArchiveFormat {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    if target_name.ends_with("-zst") || path.ends_with(".tar.zst") {
        ArchiveFormat::TarZst
    } else {
        ArchiveFormat::Zip
    }
}

pub fn parse_manifest(text: &str, manifest_url: &str, target_name: &str) -> Result<Manifest, String> {
    parse_manifest_targets(text, manifest_url, &[target_name])
}

/// Parses a release manifest, selecting the first target present from `preferred_targets` (in
/// priority order) and recording the SHA-256 of any remaining present candidates in
/// `Release::alternate_sha256s`.
pub fn parse_manifest_targets(text: &str, manifest_url: &str, preferred_targets: &[&str]) -> Result<Manifest, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| fail(format_args!("malformed manifest JSON: {e}")))?;
    if v.get("schema").and_then(Value::as_u64) != Some(1) {
        return Err("unsupported manifest schema".into());
    }
    let str_field = |obj: &Value, key: &str| -> Result<String, String> {
        obj.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| fail(format_args!("manifest missing {key}")))
    };
    let app = str_field(&v, "app")?;
    let artifact = str_field(&v, "artifact")?;
    let channel = str_field(&v, "channel")?;
    let sequence = v.get("sequence").and_then(Value::as_u64).ok_or_else(|| "manifest missing sequence".to_owned())?;
    let rel = v.get("release").ok_or_else(|| "manifest missing release".to_owned())?;
    let version = str_field(rel, "version")?;
    let rollout_u64 = rel
        .get("rollout_percent")
        .and_then(Value::as_u64)
        .ok_or_else(|| "manifest missing rollout_percent".to_owned())?;
    let rollout_percent = u8::try_from(rollout_u64)
        .ok()
        .filter(|p| *p <= 100)
        .ok_or_else(|| "manifest rollout_percent out of range".to_owned())?;
    let required = match rel.get("required") {
        None => false,
        Some(Value::Bool(b)) => *b,
        _ => return Err("manifest release.required must be a boolean".into()),
    };
    let notes_url = rel.get("notes_url").and_then(Value::as_str).map(str::to_owned);
    let parse_target = |candidate: &str, t: &Value| -> Result<Target, String> {
        let raw_url = str_field(t, "url")?;
        let url = resolve_target_url(manifest_url, &raw_url)?;
        let size = t.get("size").and_then(Value::as_u64).filter(|size| *size > 0).ok_or_else(|| "target size must be positive".to_owned())?;
        let sha256 = str_field(t, "sha256")?.to_ascii_lowercase();
        if !is_sha256_hex(&sha256) {
            return Err("target sha256 must be 64 hex chars".into());
        }
        let format = archive_format(candidate, &url);
        let patches = parse_patches(t.get("patches"), manifest_url, &sha256);
        Ok(Target { url, size, sha256, format, patches })
    };
    let mut target = None;
    let mut fallback = None;
    let mut alternate_sha256s = Vec::new();
    if let Some(targets) = rel.get("targets") {
        for &candidate in preferred_targets {
            let Some(t) = targets.get(candidate) else { continue };
            if target.is_none() {
                target = Some(parse_target(candidate, t)?);
            } else if fallback.is_none()
                && let Ok(fb) = parse_target(candidate, t)
            {
                alternate_sha256s.push(fb.sha256.clone());
                fallback = Some(fb);
            } else if let Some(sha) = t.get("sha256").and_then(Value::as_str)
                && sha.len() == 64
                && sha.bytes().all(|b| b.is_ascii_hexdigit())
            {
                alternate_sha256s.push(sha.to_ascii_lowercase());
            }
        }
    }
    Ok(Manifest {
        app,
        artifact,
        channel,
        sequence,
        release: Release { version, notes_url, rollout_percent, required, target, fallback, alternate_sha256s },
    })
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parses optional `patches` entries leniently so unknown future formats or malformed patch
/// metadata never prevent a valid full-archive update.
fn parse_patches(value: Option<&Value>, manifest_url: &str, target_sha256: &str) -> Vec<Patch> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let from_sha256 = item.get("from_sha256").and_then(Value::as_str)?.to_ascii_lowercase();
            let sha256 = item.get("sha256").and_then(Value::as_str)?.to_ascii_lowercase();
            if !is_sha256_hex(&from_sha256) || !is_sha256_hex(&sha256) {
                return None;
            }
            if from_sha256 == target_sha256 || sha256 == target_sha256 || sha256 == from_sha256 {
                return None;
            }
            let format = item.get("format").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
            let raw_url = item.get("url").and_then(Value::as_str).filter(|s| !s.is_empty())?;
            let url = resolve_target_url(manifest_url, raw_url).ok()?;
            let size = item.get("size").and_then(Value::as_u64).filter(|s| *s > 0)?;
            let from_version = item.get("from_version").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
            Some(Patch { from_sha256, from_version, format, url, size, sha256 })
        })
        .collect()
}

fn normalized_version(version: &str) -> &str {
    let version = version.trim();
    version.strip_prefix(['v', 'V']).unwrap_or(version).trim()
}

fn numeric(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

fn version_fields(version: &str) -> Option<(&str, Option<&str>)> {
    let (base, suffix) = version.split_once('-').map_or((version, None), |(base, suffix)| (base, Some(suffix)));
    if !base.split('.').all(numeric)
        || suffix.is_some_and(|suffix| suffix.split('.').any(|part| {
            part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }))
    {
        return None;
    }
    Some((base, suffix))
}

fn compare_numeric(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn compare_prerelease(a: Option<&str>, b: Option<&str>) -> Ordering {
    let (a, b) = match (a, b) {
        (None, None) => return Ordering::Equal,
        (None, Some(_)) => return Ordering::Greater,
        (Some(_), None) => return Ordering::Less,
        (Some(a), Some(b)) => (a, b),
    };
    let mut a = a.split('.');
    let mut b = b.split('.');
    loop {
        let order = match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a), Some(b)) => match (numeric(a), numeric(b)) {
                (true, true) => compare_numeric(a, b),
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) => a.cmp(b),
            },
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let (a, a_suffix) = version_fields(a)?;
    let (b, b_suffix) = version_fields(b)?;
    let mut a = a.split('.');
    let mut b = b.split('.');
    loop {
        let order = match (a.next(), b.next()) {
            (None, None) => return Some(compare_prerelease(a_suffix, b_suffix)),
            (a, b) => compare_numeric(a.unwrap_or("0"), b.unwrap_or("0")),
        };
        if order != Ordering::Equal {
            return Some(order);
        }
    }
}

pub fn decide(
    manifest: &Manifest,
    expected_channel: &str,
    running_version: &str,
    installed_sha256: Option<&str>,
    rollout_bucket: u8,
) -> Result<Decision, String> {
    if manifest.app != APP_NAME {
        return Err(fail(format_args!("wrong app in manifest: {}", manifest.app)));
    }
    if manifest.artifact != ARTIFACT_NAME {
        return Err(fail(format_args!("wrong artifact in manifest: {}", manifest.artifact)));
    }
    if manifest.channel != expected_channel {
        return Err(fail(format_args!("wrong channel in manifest: {}", manifest.channel)));
    }
    let Some(target) = &manifest.release.target else {
        return Ok(Decision::NoTarget);
    };
    let released = normalized_version(&manifest.release.version);
    let running = normalized_version(running_version);
    let already_running = compare_versions(released, running).map_or_else(
        || {
            released == running || installed_sha256.is_some_and(|sha| {
                sha.eq_ignore_ascii_case(&target.sha256)
                    || manifest.release.alternate_sha256s.iter().any(|alt| sha.eq_ignore_ascii_case(alt))
            })
        },
        |order| order != Ordering::Greater,
    );
    if already_running {
        return Ok(Decision::UpToDate);
    }
    if !manifest.release.required
        && (manifest.release.rollout_percent == 0 || rollout_bucket >= manifest.release.rollout_percent)
    {
        return Ok(Decision::RolloutDeferred { version: manifest.release.version.clone() });
    }
    Ok(Decision::Install {
        version: manifest.release.version.clone(),
        target: target.clone(),
        fallback: manifest.release.fallback.clone(),
    })
}
