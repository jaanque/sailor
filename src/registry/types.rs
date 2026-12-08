// Registry data types, package spec/name validation, platform checks, and version resolution.

use crate::cache::DiskCache;
use crate::config::RegistryConfig;
use crate::semver;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub config: RegistryConfig,
    pub cache: DiskCache,
    pub production: bool,
    pub frozen_lockfile: bool,
    pub offline: bool,
    pub ignore_scripts: bool,
    pub quiet: bool,
    pub verbose: bool,
}

impl InstallOptions {
    pub fn from_env(cwd: &Path, cli_registry: Option<&str>) -> Self {
        Self {
            config: RegistryConfig::load(cwd, cli_registry),
            cache: DiskCache::default_dir(),
            production: false,
            frozen_lockfile: false,
            offline: false,
            ignore_scripts: false,
            quiet: false,
            verbose: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RootSpec {
    pub alias: String,
    pub pkg_name: String,
    pub range: String,
    pub is_dev: bool,
    pub is_optional: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RegistryManifest {
    #[serde(rename = "dist-tags", default)]
    pub dist_tags: HashMap<String, String>,
    #[serde(default)]
    pub versions: HashMap<String, VersionInfo>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub license: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VersionInfo {
    pub version: String,
    #[serde(default)]
    pub dependencies: BTreeMap<String, String>,
    #[serde(rename = "optionalDependencies", default)]
    pub optional_dependencies: BTreeMap<String, String>,
    #[serde(rename = "peerDependencies", default)]
    pub peer_dependencies: BTreeMap<String, String>,
    #[serde(default)]
    pub deprecated: Option<String>,
    #[serde(default)]
    pub os: Vec<String>,
    #[serde(default)]
    pub cpu: Vec<String>,
    pub dist: DistInfo,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DistInfo {
    pub tarball: String,
    #[serde(default)]
    pub integrity: Option<String>,
    #[serde(default)]
    pub shasum: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OutdatedEntry {
    pub name: String,
    pub current: String,
    pub wanted: String,
    pub latest: String,
    pub dep_type: &'static str,
}

pub fn parse_spec(spec: &str) -> (&str, Option<&str>) {
    if let Some(rest) = spec.strip_prefix('@') {
        if let Some(idx) = rest.find('@') {
            let split_at = idx + 1;
            return (&spec[..split_at], Some(&spec[split_at + 1..]));
        }
        return (spec, None);
    }
    match spec.split_once('@') {
        Some((name, range)) => (name, Some(range)),
        None => (spec, None),
    }
}

pub fn parse_dep_spec(alias: &str, spec: &str) -> (String, String) {
    if let Some(rest) = spec.strip_prefix("npm:") {
        let (real_name, range) = parse_spec(rest);
        return (
            real_name.to_string(),
            range.unwrap_or("latest").to_string(),
        );
    }
    (alias.to_string(), spec.to_string())
}

fn is_valid_pkg_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('.')
        && !seg.starts_with('_')
        && !seg.contains("..")
        && seg
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.'))
}

pub fn is_valid_pkg_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 214 {
        return false;
    }
    if let Some(rest) = name.strip_prefix('@') {
        let Some((scope, pkg)) = rest.split_once('/') else {
            return false;
        };
        !pkg.contains('/') && is_valid_pkg_segment(scope) && is_valid_pkg_segment(pkg)
    } else {
        !name.contains('/') && is_valid_pkg_segment(name)
    }
}

pub(super) fn current_npm_os() -> &'static str {
    match env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

pub(super) fn current_npm_cpu() -> &'static str {
    match env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    }
}

fn matches_platform_list(allowed: &[String], current: &str) -> bool {
    if allowed.is_empty() {
        return true;
    }
    let mut has_positive = false;
    let mut matched_positive = false;
    for entry in allowed {
        if let Some(neg) = entry.strip_prefix('!') {
            if neg == current {
                return false;
            }
        } else {
            has_positive = true;
            if entry == current {
                matched_positive = true;
            }
        }
    }
    !has_positive || matched_positive
}

pub(super) fn matches_platform(info: &VersionInfo) -> bool {
    matches_platform_list(&info.os, current_npm_os())
        && matches_platform_list(&info.cpu, current_npm_cpu())
}

pub fn resolve_version<'a>(
    manifest: &'a RegistryManifest,
    range: Option<&str>,
) -> Result<&'a VersionInfo, String> {
    let range = range.unwrap_or("latest").trim();
    if let Some(tagged) = manifest.dist_tags.get(range)
        && let Some(info) = manifest.versions.get(tagged)
    {
        return Ok(info);
    }
    let best = semver::resolve_best(manifest.versions.keys().map(String::as_str), range)
        .ok_or_else(|| format!("no version matching '{range}'"))?;
    manifest
        .versions
        .get(best)
        .ok_or_else(|| format!("missing version '{best}'"))
}
