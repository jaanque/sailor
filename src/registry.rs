// Resolves npm dependencies, manages lockfile/cache, verifies tarball integrity, and unpacks packages.
// Supports concurrent downloads, conflict nesting, optional/dev/peer deps, and security guards.

use crate::cache::DiskCache;
use crate::config::{DEFAULT_REGISTRY, RegistryConfig};
use crate::lockfile::{LOCKFILE_NAME, LockedPackage, Lockfile, standard_tarball_url};
use crate::package::PackageJson;
use crate::semver;
use crate::ui;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use flate2::read::GzDecoder;
use ring::digest;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tar::{Archive, EntryType};
use url::{Host, Url};

const MAX_MANIFEST_BYTES: u64 = 50 * 1024 * 1024;
const MAX_TARBALL_BYTES: u64 = 100 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_TAR_ENTRIES: usize = 50_000;
const MAX_REDIRECTS: usize = 3;
const CONCURRENCY: usize = 8;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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

fn current_npm_os() -> &'static str {
    match env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

fn current_npm_cpu() -> &'static str {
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

fn matches_platform(info: &VersionInfo) -> bool {
    matches_platform_list(&info.os, current_npm_os())
        && matches_platform_list(&info.cpu, current_npm_cpu())
}

fn encode_pkg_url(registry: &str, name: &str) -> String {
    let encoded = if name.starts_with('@') {
        name.replacen('/', "%2F", 1)
    } else {
        name.to_string()
    };
    format!("{registry}/{encoded}")
}

fn make_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .redirects(0)
        .build()
}

pub fn fetch_manifest_uncached(
    agent: &ureq::Agent,
    name: &str,
    options: &InstallOptions,
) -> Result<RegistryManifest, String> {
    if !is_valid_pkg_name(name) {
        return Err(format!("invalid package name '{name}'"));
    }
    let registry = options.config.registry_for_pkg(name);
    if let Some(cached) = options.cache.get_manifest(registry, name, options.offline) {
        let parsed = serde_json::from_slice::<RegistryManifest>(&cached);
        drop(cached);
        if let Ok(manifest) = parsed {
            return Ok(manifest);
        }
    }
    if options.offline {
        return Err(format!("package '{name}' not found in offline cache"));
    }

    let url = encode_pkg_url(registry, name);
    let mut req = agent
        .get(&url)
        .set("Accept", "application/vnd.npm.install-v1+json");
    if let Some(token) = options.config.auth_token_for_url(&url) {
        req = req.set("Authorization", &format!("Bearer {token}"));
    }
    let resp = req.call().map_err(|e| format!("GET {url} failed: {e}"))?;
    let mut body = Vec::new();
    resp.into_reader()
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|e| format!("read {url} failed: {e}"))?;
    if body.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!("manifest from {url} exceeds maximum allowed size"));
    }
    options.cache.put_manifest(registry, name, &body);
    serde_json::from_slice(&body).map_err(|e| format!("invalid JSON from {url}: {e}"))
}

fn prefetch_manifests(
    agent: &ureq::Agent,
    cache: &mut HashMap<String, RegistryManifest>,
    names: &[String],
    options: &InstallOptions,
) {
    let missing: Vec<String> = names
        .iter()
        .filter(|n| !cache.contains_key(n.as_str()) && is_valid_pkg_name(n))
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if missing.len() <= 1 {
        return;
    }

    let next_idx = AtomicUsize::new(0);
    let worker_count = CONCURRENCY.min(missing.len());
    let results: Vec<(String, Result<RegistryManifest, String>)> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..worker_count)
            .map(|_| {
                let next_ref = &next_idx;
                let missing_ref = &missing;
                s.spawn(move || {
                    let mut local = Vec::new();
                    loop {
                        let i = next_ref.fetch_add(1, Ordering::Relaxed);
                        if i >= missing_ref.len() {
                            break;
                        }
                        let name = &missing_ref[i];
                        let res = fetch_manifest_uncached(agent, name, options);
                        local.push((name.clone(), res));
                    }
                    local
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect()
    });
    for (name, res) in results {
        if let Ok(m) = res {
            cache.insert(name, m);
        }
    }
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

fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 0b0100_0000;
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || is_cgnat
}

fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    let seg0 = ip.segments()[0];
    let is_unique_local = (seg0 & 0xfe00) == 0xfc00;
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_forbidden_ipv4(v4);
    }
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || is_unique_local
        || is_link_local
}

fn validate_tarball_url(raw: &str) -> Result<Url, String> {
    let parsed = Url::parse(raw).map_err(|e| format!("invalid tarball URL '{raw}': {e}"))?;
    if parsed.scheme() != "https" {
        return Err(format!("refusing non-HTTPS tarball URL: {raw}"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "refusing tarball URL with embedded credentials: {raw}"
        ));
    }
    match parsed.host() {
        Some(Host::Domain(domain)) => {
            let d = domain.trim_end_matches('.').to_ascii_lowercase();
            if d.is_empty()
                || d == "localhost"
                || d.ends_with(".localhost")
                || d.ends_with(".local")
                || d.ends_with(".internal")
            {
                return Err(format!("refusing local/internal tarball host: {raw}"));
            }
        }
        Some(Host::Ipv4(ip)) => {
            if is_forbidden_ipv4(ip) {
                return Err(format!("refusing private/loopback tarball IP: {raw}"));
            }
        }
        Some(Host::Ipv6(ip)) => {
            if is_forbidden_ipv6(ip) {
                return Err(format!("refusing private/loopback tarball IP: {raw}"));
            }
        }
        None => return Err(format!("tarball URL missing host: {raw}")),
    }
    Ok(parsed)
}

fn decode_hex_sha1(hex: &str) -> Result<[u8; 20], String> {
    let hex = hex.trim();
    if hex.len() != 40 {
        return Err("invalid shasum length".into());
    }
    let mut out = [0u8; 20];
    for (i, chunk) in hex.as_bytes().chunks_exact(2).enumerate() {
        let s = std::str::from_utf8(chunk).map_err(|_| "invalid shasum encoding")?;
        out[i] = u8::from_str_radix(s, 16).map_err(|_| "invalid shasum hex")?;
    }
    Ok(out)
}

fn select_integrity_spec(dist: &DistInfo) -> Result<(&'static digest::Algorithm, Vec<u8>, &'static str), String> {
    if let Some(integrity) = &dist.integrity {
        for token in integrity.split_whitespace() {
            let Some((alg, b64)) = token.split_once('-') else {
                continue;
            };
            let algorithm = match alg {
                "sha512" => &digest::SHA512,
                "sha384" => &digest::SHA384,
                "sha256" => &digest::SHA256,
                _ => continue,
            };
            let expected = BASE64
                .decode(b64)
                .map_err(|e| format!("invalid base64 in integrity '{integrity}': {e}"))?;
            let label = match alg {
                "sha512" => "sha512",
                "sha384" => "sha384",
                _ => "sha256",
            };
            return Ok((algorithm, expected, label));
        }
        return Err(format!("unsupported integrity algorithm in '{integrity}'"));
    }

    if let Some(shasum) = &dist.shasum {
        let expected = decode_hex_sha1(shasum)?;
        return Ok((&digest::SHA1_FOR_LEGACY_USE_ONLY, expected.to_vec(), "sha1"));
    }

    Err("refusing package without dist.integrity or dist.shasum".into())
}

#[cfg(test)]
fn verify_tarball_integrity(bytes: &[u8], dist: &DistInfo) -> Result<(), String> {
    let (algorithm, expected, label) = select_integrity_spec(dist)?;
    let actual = digest::digest(algorithm, bytes);
    if actual.as_ref() != expected.as_slice() {
        return Err(format!("integrity check failed for {label}: tarball digest mismatch"));
    }
    Ok(())
}

fn verify_tarball_reader<R: Read>(mut reader: R, dist: &DistInfo) -> Result<(), String> {
    let (algorithm, expected, label) = select_integrity_spec(dist)?;
    let mut ctx = digest::Context::new(algorithm);
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("read tarball for verification failed: {e}"))?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    let actual = ctx.finish();
    if actual.as_ref() != expected.as_slice() {
        return Err(format!(
            "integrity check failed for {label}: tarball digest mismatch"
        ));
    }
    Ok(())
}

/// Streams a tarball from HTTPS into `dest_file` while computing and verifying its digest
/// in a fixed 32 KB buffer, avoiding buffering the entire archive in RAM.
fn download_and_verify_tarball_to_file(
    agent: &ureq::Agent,
    dist: &DistInfo,
    dest_file: &Path,
    options: &InstallOptions,
) -> Result<(), String> {
    let (algorithm, expected, label) = select_integrity_spec(dist)?;
    let mut current = validate_tarball_url(&dist.tarball)?;
    for _ in 0..=MAX_REDIRECTS {
        let mut req = agent.get(current.as_str());
        if let Some(token) = options.config.auth_token_for_url(current.as_str()) {
            req = req.set("Authorization", &format!("Bearer {token}"));
        }
        let resp = req
            .call()
            .map_err(|e| format!("download {current} failed: {e}"))?;
        if (300..400).contains(&resp.status()) {
            let loc = resp
                .header("location")
                .ok_or_else(|| format!("redirect without Location header from {current}"))?;
            let next = current
                .join(loc)
                .map_err(|e| format!("invalid redirect URL '{loc}': {e}"))?;
            current = validate_tarball_url(next.as_str())?;
            continue;
        }

        let file = File::create(dest_file)
            .map_err(|e| format!("create {}: {e}", dest_file.display()))?;
        let mut writer = BufWriter::new(file);
        let mut reader = resp.into_reader().take(MAX_TARBALL_BYTES + 1);
        let mut ctx = digest::Context::new(algorithm);
        let mut buf = [0u8; 32 * 1024];
        let mut total: u64 = 0;

        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("read tarball {current} failed: {e}"))?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > MAX_TARBALL_BYTES {
                return Err(format!("tarball {current} exceeds maximum allowed size"));
            }
            ctx.update(&buf[..n]);
            writer
                .write_all(&buf[..n])
                .map_err(|e| format!("write {}: {e}", dest_file.display()))?;
        }
        writer
            .flush()
            .map_err(|e| format!("flush {}: {e}", dest_file.display()))?;

        let actual = ctx.finish();
        if actual.as_ref() != expected.as_slice() {
            return Err(format!(
                "integrity check failed for {label}: tarball digest mismatch"
            ));
        }
        return Ok(());
    }
    Err(format!("too many redirects downloading {}", dist.tarball))
}

fn sanitize_tar_rel_path(raw_path: &Path) -> Result<Option<PathBuf>, String> {
    let mut comps = raw_path
        .components()
        .skip_while(|c| matches!(c, Component::CurDir));
    if comps.next().is_none() {
        return Ok(None);
    }
    let mut rel = PathBuf::new();
    for comp in comps {
        match comp {
            Component::Normal(part) => {
                if part.to_string_lossy().contains('\0') {
                    return Err("null byte in tarball path".into());
                }
                rel.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "unsafe path traversal in tarball: {}",
                    raw_path.display()
                ));
            }
        }
    }
    if rel.as_os_str().is_empty() {
        Ok(None)
    } else {
        Ok(Some(rel))
    }
}

pub fn remove_path_if_exists(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || meta.is_file() {
                fs::remove_file(path).map_err(|e| format!("remove {}: {e}", path.display()))
            } else {
                fs::remove_dir_all(path).map_err(|e| format!("clean {}: {e}", path.display()))
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("stat {}: {e}", path.display())),
    }
}

#[cfg(test)]
fn unpack_tarball_bytes(bytes: &[u8], dest: &Path) -> Result<(), String> {
    let parent = dest
        .parent()
        .ok_or_else(|| format!("invalid destination path: {}", dest.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;

    let tmp_id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = parent.join(format!(".sailor-tmp-{}-{tmp_id}", std::process::id()));
    remove_path_if_exists(&tmp_dir)?;
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("mkdir {}: {e}", tmp_dir.display()))?;

    let result = unpack_into_dir(io::Cursor::new(bytes), &tmp_dir);
    if result.is_err() {
        let _ = fs::remove_dir_all(&tmp_dir);
        return result;
    }

    remove_path_if_exists(dest)?;
    if let Err(e) = fs::rename(&tmp_dir, dest) {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(format!("install {}: {e}", dest.display()));
    }
    Ok(())
}

fn unpack_into_dir<R: Read>(reader: R, tmp_dir: &Path) -> Result<(), String> {
    let gz = GzDecoder::new(reader);
    let mut archive = Archive::new(gz);
    let entries = archive
        .entries()
        .map_err(|e| format!("read tar archive: {e}"))?;

    let mut entry_count: usize = 0;
    let mut total_unpacked: u64 = 0;

    for entry in entries {
        entry_count += 1;
        if entry_count > MAX_TAR_ENTRIES {
            return Err("tarball exceeds maximum allowed entry count".into());
        }

        let mut entry = entry.map_err(|e| format!("tar entry error: {e}"))?;
        let entry_type = entry.header().entry_type();
        if !matches!(
            entry_type,
            EntryType::Directory | EntryType::Regular | EntryType::Continuous
        ) {
            continue;
        }

        let raw_path = entry
            .path()
            .map_err(|e| format!("tar path error: {e}"))?
            .into_owned();
        let Some(rel) = sanitize_tar_rel_path(&raw_path)? else {
            continue;
        };
        let target = tmp_dir.join(&rel);

        if entry_type == EntryType::Directory {
            fs::create_dir_all(&target).map_err(|e| format!("mkdir {}: {e}", target.display()))?;
            continue;
        }

        let declared_size = entry.header().size().unwrap_or(0);
        if total_unpacked.saturating_add(declared_size) > MAX_UNPACKED_BYTES {
            return Err("tarball exceeds maximum unpacked size limit".into());
        }

        if let Some(p) = target.parent() {
            fs::create_dir_all(p).map_err(|e| format!("mkdir {}: {e}", p.display()))?;
        }

        let remaining = MAX_UNPACKED_BYTES - total_unpacked;
        let mut out_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| format!("create {}: {e}", target.display()))?;

        let written = io::copy(&mut (&mut entry).take(remaining + 1), &mut out_file)
            .map_err(|e| format!("unpack {}: {e}", target.display()))?;
        total_unpacked = total_unpacked.saturating_add(written);
        if total_unpacked > MAX_UNPACKED_BYTES {
            return Err("tarball exceeds maximum unpacked size limit".into());
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let raw_mode = entry.header().mode().unwrap_or(0o644);
            let sanitized_mode = if (raw_mode & 0o100) != 0 { 0o755 } else { 0o644 };
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(sanitized_mode));
        }
    }
    Ok(())
}

fn populate_store_from_reader<R: Read>(reader: R, store_dir: &Path) -> Result<(), String> {
    if store_dir.join(".sailor-ready").exists() {
        return Ok(());
    }
    let parent = store_dir
        .parent()
        .ok_or_else(|| format!("invalid store path: {}", store_dir.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;

    let tmp_id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = parent.join(format!(".store-tmp-{}-{tmp_id}", std::process::id()));
    remove_path_if_exists(&tmp_dir)?;
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("mkdir {}: {e}", tmp_dir.display()))?;

    if let Err(e) = unpack_into_dir(reader, &tmp_dir) {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(e);
    }
    if let Err(e) = fs::write(tmp_dir.join(".sailor-ready"), b"") {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(format!("mark store ready: {e}"));
    }

    if let Err(e) = fs::rename(&tmp_dir, store_dir) {
        let _ = fs::remove_dir_all(&tmp_dir);
        if !store_dir.join(".sailor-ready").exists() {
            return Err(format!("populate store {}: {e}", store_dir.display()));
        }
    }
    Ok(())
}

fn fetch_and_extract_tarball(
    agent: &ureq::Agent,
    dist: &DistInfo,
    dest: &Path,
    options: &InstallOptions,
    use_dir_symlink: bool,
) -> Result<(), String> {
    let cache_key = dist
        .integrity
        .as_deref()
        .or(dist.shasum.as_deref())
        .unwrap_or(dist.tarball.as_str());

    let store_dir = options.cache.store_dir(cache_key);
    if !store_dir.join(".sailor-ready").exists() {
        if let Some(tgz_path) = options.cache.tarball_path_if_exists(cache_key) {
            let f1 = File::open(&tgz_path)
                .map_err(|e| format!("open {}: {e}", tgz_path.display()))?;
            if verify_tarball_reader(BufReader::new(f1), dist).is_ok() {
                let f2 = File::open(&tgz_path)
                    .map_err(|e| format!("open {}: {e}", tgz_path.display()))?;
                populate_store_from_reader(BufReader::new(f2), &store_dir)?;
            } else if options.offline {
                return Err(format!(
                    "cached tarball {} failed integrity check",
                    dist.tarball
                ));
            } else {
                download_stream_to_store(agent, dist, &store_dir, options)?;
            }
        } else if options.offline {
            return Err(format!(
                "tarball {} not found in offline cache",
                dist.tarball
            ));
        } else {
            download_stream_to_store(agent, dist, &store_dir, options)?;
        }
    }

    if use_dir_symlink {
        crate::cache::link_dir_to_store(&store_dir, dest)
    } else {
        crate::cache::materialize_from_store(&store_dir, dest)
    }
}

fn download_stream_to_store(
    agent: &ureq::Agent,
    dist: &DistInfo,
    store_dir: &Path,
    options: &InstallOptions,
) -> Result<(), String> {
    let parent = store_dir
        .parent()
        .ok_or_else(|| format!("invalid store path: {}", store_dir.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    let tmp_id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_tgz = parent.join(format!(".dl-{}-{tmp_id}.tgz.tmp", std::process::id()));

    let res = (|| {
        download_and_verify_tarball_to_file(agent, dist, &tmp_tgz, options)?;
        let f = File::open(&tmp_tgz).map_err(|e| format!("open {}: {e}", tmp_tgz.display()))?;
        populate_store_from_reader(BufReader::new(f), store_dir)
    })();

    let _ = fs::remove_file(&tmp_tgz);
    res
}

fn is_safe_bin_name(cmd: &str) -> bool {
    if cmd.is_empty()
        || cmd.starts_with('-')
        || cmd.contains('\0')
        || cmd
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return false;
    }
    let mut cmd_components = Path::new(cmd).components();
    matches!(
        (cmd_components.next(), cmd_components.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn link_bins(pkg_dir: &Path, pkg_name: &str, bin_dir: &Path) -> Result<(), String> {
    let pkg_json_path = pkg_dir.join("package.json");
    if !pkg_json_path.exists() {
        return Ok(());
    }
    let pkg = PackageJson::load(&pkg_json_path)?;
    let Some(bin) = pkg.bin else {
        return Ok(());
    };

    let mut bins: Vec<(String, String)> = Vec::new();
    match bin {
        Value::String(rel) => {
            let cmd = pkg_name.rsplit('/').next().unwrap_or(pkg_name).to_string();
            bins.push((cmd, rel));
        }
        Value::Object(map) => {
            for (cmd, val) in map {
                if let Some(rel) = val.as_str() {
                    bins.push((cmd, rel.to_string()));
                }
            }
        }
        _ => {}
    }

    if bins.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(bin_dir).map_err(|e| format!("mkdir {}: {e}", bin_dir.display()))?;

    let Ok(canon_pkg_dir) = fs::canonicalize(pkg_dir) else {
        return Ok(());
    };

    for (cmd, rel) in bins {
        if !is_safe_bin_name(&cmd) {
            continue;
        }
        let rel_trimmed = rel.trim_start_matches("./");
        if rel_trimmed.is_empty() || rel_trimmed.starts_with('/') || rel_trimmed.starts_with('\\') {
            continue;
        }
        let target = pkg_dir.join(rel_trimmed);
        let Ok(canon_target) = fs::canonicalize(&target) else {
            continue;
        };
        if !canon_target.starts_with(&canon_pkg_dir)
            || canon_target == canon_pkg_dir
            || !canon_target.is_file()
        {
            continue;
        }
        let link_path = bin_dir.join(&cmd);
        if fs::symlink_metadata(&link_path).is_ok() {
            let points_to_same_pkg = fs::canonicalize(&link_path)
                .map(|existing| existing.starts_with(&canon_pkg_dir))
                .unwrap_or(false);
            if !points_to_same_pkg {
                eprintln!(
                    "warning: binary '{cmd}' from '{pkg_name}' conflicts with existing binary, skipping"
                );
                continue;
            }
            let _ = fs::remove_file(&link_path);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let perms = fs::Permissions::from_mode(0o755);
            let _ = fs::set_permissions(&canon_target, perms);
            let link_target = pkg_dir.join(rel_trimmed);
            symlink(&link_target, &link_path)
                .map_err(|e| format!("symlink {}: {e}", link_path.display()))?;
        }
        #[cfg(not(unix))]
        {
            fs::copy(&canon_target, &link_path)
                .map_err(|e| format!("copy {}: {e}", link_path.display()))?;
        }
    }
    Ok(())
}

pub fn cleanup_broken_bins(bin_dir: &Path) -> Result<(), String> {
    if !bin_dir.exists() {
        return Ok(());
    }
    let entries = fs::read_dir(bin_dir).map_err(|e| format!("read {}: {e}", bin_dir.display()))?;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.file_type().is_symlink()
            && !path.exists()
        {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

/// Walks up ancestor `node_modules` directories from `parent_rel` to find an already-resolved
/// package matching `range`, mirroring Node's module resolution.
fn find_satisfying_ancestor(
    resolved: &BTreeMap<String, LockedPackage>,
    parent_rel: &str,
    alias: &str,
    range: &str,
) -> Option<String> {
    let mut cur = parent_rel.to_string();
    loop {
        let candidate = if cur.is_empty() {
            format!("node_modules/{alias}")
        } else {
            format!("{cur}/node_modules/{alias}")
        };
        if let Some(pkg) = resolved.get(&candidate)
            && semver::matches(range, &pkg.version)
        {
            return Some(candidate);
        }
        if cur.is_empty() {
            break;
        }
        if let Some(idx) = cur.rfind("/node_modules/") {
            cur.truncate(idx);
        } else {
            cur.clear();
        }
    }
    None
}

fn lockfile_satisfies_roots(lock: &Lockfile, roots: &[RootSpec]) -> bool {
    roots.iter().all(|r| {
        let key = format!("node_modules/{}", r.alias);
        match lock.packages.get(&key) {
            Some(locked) => semver::matches(&r.range, &locked.version),
            None => r.is_optional,
        }
    })
}

pub fn resolve_and_install(
    root_dir: &Path,
    roots: &[RootSpec],
    force_resolve: bool,
    options: &InstallOptions,
) -> Result<Vec<(String, String)>, String> {
    let lock_path = root_dir.join(LOCKFILE_NAME);
    let existing_lock = if lock_path.exists() {
        Some(Lockfile::load(&lock_path)?)
    } else {
        None
    };

    if options.frozen_lockfile {
        let Some(ref lock) = existing_lock else {
            return Err("missing sailor.lock with --frozen-lockfile".into());
        };
        if !lockfile_satisfies_roots(lock, roots) {
            return Err("sailor.lock is out of sync with package.json (--frozen-lockfile)".into());
        }
    }

    let use_lock = !force_resolve
        && existing_lock
            .as_ref()
            .is_some_and(|l| lockfile_satisfies_roots(l, roots));

    let agent = make_agent();
    let mut lock_packages: BTreeMap<String, LockedPackage> = BTreeMap::new();
    let mut resolved_roots: Vec<(String, String)> = Vec::new();
    let mut peer_checks: Vec<(String, String, String)> = Vec::new();

    if use_lock {
        let lock = existing_lock.unwrap();
        for (path, pkg) in lock.packages {
            if options.production && pkg.dev {
                continue;
            }
            lock_packages.insert(path, pkg);
        }
        for r in roots {
            if let Some(locked) = lock_packages.get(&format!("node_modules/{}", r.alias)) {
                resolved_roots.push((r.alias.clone(), locked.version.clone()));
            }
        }
    } else {
        let mut manifest_cache: HashMap<String, RegistryManifest> = HashMap::new();
        // Queue items: (parent_rel_path, alias, real_pkg_name, range, is_dev, is_optional)
        let mut queue: VecDeque<(String, String, String, String, bool, bool)> = roots
            .iter()
            .map(|r| {
                (
                    String::new(),
                    r.alias.clone(),
                    r.pkg_name.clone(),
                    r.range.clone(),
                    r.is_dev,
                    r.is_optional,
                )
            })
            .collect();

        while !queue.is_empty() {
            let frontier_names: Vec<String> = queue
                .iter()
                .map(|(_, _, pkg_name, _, _, _)| pkg_name.clone())
                .collect();
            prefetch_manifests(&agent, &mut manifest_cache, &frontier_names, options);

            let batch_len = queue.len();
            for _ in 0..batch_len {
                let Some((parent_rel, alias, pkg_name, range, is_dev, is_optional)) =
                    queue.pop_front()
                else {
                    break;
                };

                if parent_rel.is_empty() && options.production && is_dev {
                    continue;
                }

                // Check if an ancestor node_modules already satisfies this dependency
                if !parent_rel.is_empty()
                    && find_satisfying_ancestor(&lock_packages, &parent_rel, &alias, &range)
                        .is_some()
                {
                    continue;
                }

                let top_key = format!("node_modules/{alias}");
                let install_key = if !lock_packages.contains_key(&top_key) {
                    top_key
                } else if parent_rel.is_empty() {
                    top_key
                } else {
                    format!("{parent_rel}/node_modules/{alias}")
                };

                if lock_packages.contains_key(&install_key) && !parent_rel.is_empty() {
                    continue;
                }

                if !manifest_cache.contains_key(&pkg_name) {
                    match fetch_manifest_uncached(&agent, &pkg_name, options) {
                        Ok(m) => {
                            manifest_cache.insert(pkg_name.clone(), m);
                        }
                        Err(e) => {
                            if is_optional {
                                if options.verbose {
                                    eprintln!("warning: skipping optional package '{pkg_name}': {e}");
                                }
                                continue;
                            }
                            return Err(e);
                        }
                    }
                }

                let manifest = &manifest_cache[&pkg_name];
                let info = match resolve_version(manifest, Some(&range)) {
                    Ok(i) => i,
                    Err(e) => {
                        if is_optional {
                            if options.verbose {
                                eprintln!("warning: skipping optional package '{pkg_name}': {e}");
                            }
                            continue;
                        }
                        return Err(e);
                    }
                };

                if !matches_platform(info) {
                    if is_optional {
                        if options.verbose {
                            eprintln!(
                                "warning: skipping optional package '{pkg_name}@{}' (platform mismatch)",
                                info.version
                            );
                        }
                        continue;
                    }
                    return Err(format!(
                        "package '{pkg_name}@{}' is incompatible with current platform ({}/{})",
                        info.version,
                        current_npm_os(),
                        current_npm_cpu()
                    ));
                }

                if let Some(dep_msg) = &info.deprecated
                    && !options.quiet
                {
                    ui::warn(&format!("deprecated {pkg_name}@{}: {dep_msg}", info.version));
                }

                for (peer_name, peer_range) in &info.peer_dependencies {
                    peer_checks.push((
                        format!("{pkg_name}@{}", info.version),
                        peer_name.clone(),
                        peer_range.clone(),
                    ));
                }

                if parent_rel.is_empty() {
                    resolved_roots.push((alias.clone(), info.version.clone()));
                }

                let resolved = if alias == pkg_name
                    && info.dist.tarball
                        == standard_tarball_url(DEFAULT_REGISTRY, &pkg_name, &info.version)
                {
                    None
                } else {
                    Some(info.dist.tarball.clone())
                };
                let shasum = if info.dist.integrity.is_some() {
                    None
                } else {
                    info.dist.shasum.clone()
                };
                let locked = LockedPackage {
                    version: info.version.clone(),
                    resolved,
                    integrity: info.dist.integrity.clone(),
                    shasum,
                    dependencies: info.dependencies.clone(),
                    optional_dependencies: info.optional_dependencies.clone(),
                    dev: is_dev,
                    optional: is_optional,
                };
                lock_packages.insert(install_key.clone(), locked);

                for (dep_alias, dep_spec) in &info.dependencies {
                    let (dep_real, dep_range) = parse_dep_spec(dep_alias, dep_spec);
                    queue.push_back((
                        install_key.clone(),
                        dep_alias.clone(),
                        dep_real,
                        dep_range,
                        is_dev,
                        is_optional,
                    ));
                }
                for (dep_alias, dep_spec) in &info.optional_dependencies {
                    let (dep_real, dep_range) = parse_dep_spec(dep_alias, dep_spec);
                    queue.push_back((
                        install_key.clone(),
                        dep_alias.clone(),
                        dep_real,
                        dep_range,
                        is_dev,
                        true,
                    ));
                }
            }
        }

        // Write updated lockfile (only if not frozen and not production-filtered)
        if !options.frozen_lockfile && !options.production {
            let mut new_lock = Lockfile::new();
            new_lock.packages = lock_packages.clone();
            new_lock.save(&lock_path)?;
        }
    }

    // Check peerDependencies
    if !options.quiet {
        for (requester, peer_name, peer_range) in peer_checks {
            let ok = lock_packages
                .get(&format!("node_modules/{peer_name}"))
                .is_some_and(|p| semver::matches(&peer_range, &p.version));
            if !ok {
                ui::warn(&format!(
                    "{requester} requires peer {peer_name}@{peer_range}, which is not installed"
                ));
            }
        }
    }

    // Determine which packages need downloading/unpacking
    let mut to_install: Vec<(String, LockedPackage, PathBuf)> = Vec::new();
    for (rel_path, locked) in &lock_packages {
        let dest = root_dir.join(rel_path);
        let already_same = dest.join("package.json").exists()
            && PackageJson::load(&dest.join("package.json"))
                .ok()
                .and_then(|p| p.version)
                .as_deref()
                == Some(locked.version.as_str());
        if !already_same {
            to_install.push((rel_path.clone(), locked.clone(), dest));
        }
    }

    // Identify packages that host nested `node_modules/` children due to version conflicts;
    // all other packages can be linked as a single directory symlink to the central store.
    let mut parents_with_nested: HashSet<String> = HashSet::new();
    for rel_path in lock_packages.keys() {
        if let Some((parent, _)) = rel_path.rsplit_once("/node_modules/") {
            parents_with_nested.insert(parent.to_string());
        }
    }

    // Concurrent download + verify + unpack, grouped by nesting depth so parent directories
    // are always finalized before nested `node_modules/` children are unpacked into them.
    let mut by_depth: BTreeMap<usize, Vec<(String, LockedPackage, PathBuf)>> = BTreeMap::new();
    for item in to_install {
        let depth = item.0.matches("node_modules/").count();
        by_depth.entry(depth).or_default().push(item);
    }

    let parents_ref = &parents_with_nested;
    let mut newly_installed: Vec<(String, PathBuf)> = Vec::new();
    for (_depth, level_items) in by_depth {
        if level_items.is_empty() {
            continue;
        }
        let next_idx = AtomicUsize::new(0);
        let worker_count = CONCURRENCY.min(level_items.len());
        let results: Vec<(String, PathBuf, bool, Result<(), String>)> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..worker_count)
                .map(|_| {
                    let agent_ref = &agent;
                    let next_ref = &next_idx;
                    let items_ref = &level_items;
                    s.spawn(move || {
                        let mut local = Vec::new();
                        loop {
                            let i = next_ref.fetch_add(1, Ordering::Relaxed);
                            if i >= items_ref.len() {
                                break;
                            }
                            let (rel_path, locked, dest) = &items_ref[i];
                            let dist = DistInfo {
                                tarball: locked.resolved_url(rel_path),
                                integrity: locked.integrity.clone(),
                                shasum: locked.shasum.clone(),
                            };
                            let use_symlink = !parents_ref.contains(rel_path);
                            let res = fetch_and_extract_tarball(
                                agent_ref,
                                &dist,
                                dest,
                                options,
                                use_symlink,
                            );
                            local.push((rel_path.clone(), dest.clone(), locked.optional, res));
                        }
                        local
                    })
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect()
        });

        for (rel_path, dest, is_opt, res) in results {
            match res {
                Ok(()) => {
                    if !options.quiet {
                        let ver = &lock_packages[&rel_path].version;
                        println!(
                            "  {} {}{}",
                            ui::green("+"),
                            rel_path,
                            ui::cyan(&format!("@{ver}"))
                        );
                    }
                    newly_installed.push((rel_path, dest));
                }
                Err(e) if is_opt => {
                    if options.verbose {
                        eprintln!("warning: optional install failed for {rel_path}: {e}");
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    // Link .bin sequentially for top-level packages
    let root_bin_dir = root_dir.join("node_modules/.bin");
    for (rel_path, dest) in &newly_installed {
        if rel_path.matches("node_modules/").count() == 1 {
            let pkg_name = rel_path.strip_prefix("node_modules/").unwrap_or(rel_path);
            link_bins(dest, pkg_name, &root_bin_dir)?;
        }
    }
    cleanup_broken_bins(&root_bin_dir)?;

    if !options.ignore_scripts {
        for (rel_path, dest) in &newly_installed {
            run_package_install_scripts(root_dir, rel_path, dest, options.quiet)?;
        }
    }

    Ok(resolved_roots)
}

fn run_package_install_scripts(
    root_dir: &Path,
    rel_path: &str,
    pkg_dir: &Path,
    quiet: bool,
) -> Result<(), String> {
    let pkg_json = pkg_dir.join("package.json");
    if !pkg_json.exists() {
        return Ok(());
    }
    let Ok(pkg) = PackageJson::load(&pkg_json) else {
        return Ok(());
    };
    let bin_dir = root_dir.join("node_modules/.bin");
    let current_path = env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(bin_dir).chain(env::split_paths(&current_path));
    let new_path = env::join_paths(paths).map_err(|e| format!("PATH error: {e}"))?;

    for hook in ["preinstall", "install", "postinstall"] {
        if let Some(cmd_str) = pkg.scripts.get(hook) {
            if !quiet {
                println!("> {rel_path} {hook}: {cmd_str}");
            }
            let (shell, flag) = if cfg!(windows) {
                ("cmd", "/C")
            } else {
                ("sh", "-c")
            };
            let status = std::process::Command::new(shell)
                .args([flag, cmd_str])
                .current_dir(pkg_dir)
                .env("PATH", &new_path)
                .status()
                .map_err(|e| format!("failed to run {hook} for {rel_path}: {e}"))?;
            if !status.success() {
                return Err(format!("{rel_path} {hook} script exited with {status}"));
            }
        }
    }
    Ok(())
}

pub fn prune_orphans(root_dir: &Path, pkg: &PackageJson) -> Result<Vec<String>, String> {
    let lock_path = root_dir.join(LOCKFILE_NAME);
    let mut removed = Vec::new();

    if lock_path.exists() {
        let mut lock = Lockfile::load(&lock_path)?;
        let mut reachable: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();

        for alias in pkg
            .dependencies
            .keys()
            .chain(pkg.dev_dependencies.keys())
            .chain(pkg.optional_dependencies.keys())
        {
            let key = format!("node_modules/{alias}");
            if lock.packages.contains_key(&key) {
                queue.push_back(key);
            }
        }

        while let Some(cur) = queue.pop_front() {
            if !reachable.insert(cur.clone()) {
                continue;
            }
            if let Some(locked) = lock.packages.get(&cur) {
                for dep_alias in locked
                    .dependencies
                    .keys()
                    .chain(locked.optional_dependencies.keys())
                {
                    // Find which ancestor holds this dep
                    let mut search_parent = cur.clone();
                    loop {
                        let candidate = if search_parent.is_empty() {
                            format!("node_modules/{dep_alias}")
                        } else {
                            format!("{search_parent}/node_modules/{dep_alias}")
                        };
                        if lock.packages.contains_key(&candidate) {
                            if !reachable.contains(&candidate) {
                                queue.push_back(candidate);
                            }
                            break;
                        }
                        if search_parent.is_empty() {
                            break;
                        }
                        if let Some(idx) = search_parent.rfind("/node_modules/") {
                            search_parent.truncate(idx);
                        } else {
                            search_parent.clear();
                        }
                    }
                }
            }
        }

        let orphans: Vec<String> = lock
            .packages
            .keys()
            .filter(|k| !reachable.contains(*k))
            .cloned()
            .collect();
        for key in orphans {
            lock.packages.remove(&key);
            let p = root_dir.join(&key);
            remove_path_if_exists(&p)?;
            removed.push(key);
        }
        lock.save(&lock_path)?;
    }

    cleanup_broken_bins(&root_dir.join("node_modules/.bin"))?;
    Ok(removed)
}

#[derive(Debug, Clone)]
pub struct OutdatedEntry {
    pub name: String,
    pub current: String,
    pub wanted: String,
    pub latest: String,
    pub dep_type: &'static str,
}

pub fn check_outdated(
    root_dir: &Path,
    pkg: &PackageJson,
    options: &InstallOptions,
) -> Result<Vec<OutdatedEntry>, String> {
    let mut deps: Vec<(String, String, &'static str)> = Vec::new();
    for (k, v) in &pkg.dependencies {
        deps.push((k.clone(), v.clone(), "dependencies"));
    }
    for (k, v) in &pkg.dev_dependencies {
        deps.push((k.clone(), v.clone(), "devDependencies"));
    }
    for (k, v) in &pkg.optional_dependencies {
        deps.push((k.clone(), v.clone(), "optionalDependencies"));
    }

    let agent = make_agent();
    let mut manifests = HashMap::new();
    let names: Vec<String> = deps
        .iter()
        .map(|(alias, spec, _)| parse_dep_spec(alias, spec).0)
        .collect();
    prefetch_manifests(&agent, &mut manifests, &names, options);

    let mut out = Vec::new();
    for (alias, spec, dep_type) in deps {
        let (real_name, range) = parse_dep_spec(&alias, &spec);
        let fetched;
        let manifest = match manifests.get(&real_name) {
            Some(m) => m,
            None => {
                fetched = fetch_manifest_uncached(&agent, &real_name, options)?;
                &fetched
            }
        };
        let wanted = resolve_version(&manifest, Some(&range))
            .map(|v| v.version.clone())
            .unwrap_or_else(|_| "?".into());
        let latest = resolve_version(&manifest, Some("latest"))
            .map(|v| v.version.clone())
            .unwrap_or_else(|_| "?".into());
        let current = PackageJson::load(
            &root_dir
                .join("node_modules")
                .join(&alias)
                .join("package.json"),
        )
        .ok()
        .and_then(|p| p.version)
        .unwrap_or_else(|| "missing".into());

        if current != wanted || current != latest {
            out.push(OutdatedEntry {
                name: alias,
                current,
                wanted,
                latest,
                dep_type,
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_spec_and_alias() {
        assert_eq!(parse_spec("lodash"), ("lodash", None));
        assert_eq!(parse_spec("lodash@^4.17.0"), ("lodash", Some("^4.17.0")));
        assert_eq!(parse_spec("@types/node"), ("@types/node", None));
        assert_eq!(
            parse_spec("@types/node@20.0.0"),
            ("@types/node", Some("20.0.0"))
        );
        assert_eq!(
            parse_dep_spec("my-lodash", "npm:lodash@^4.17.0"),
            ("lodash".into(), "^4.17.0".into())
        );
    }

    #[test]
    fn test_valid_pkg_name() {
        assert!(is_valid_pkg_name("express"));
        assert!(is_valid_pkg_name("@types/node"));
        assert!(is_valid_pkg_name("lodash.merge"));
        assert!(!is_valid_pkg_name("../etc"));
        assert!(!is_valid_pkg_name("/etc/passwd"));
        assert!(!is_valid_pkg_name(".hidden"));
        assert!(!is_valid_pkg_name("_private"));
        assert!(!is_valid_pkg_name("@scope/a/b"));
        assert!(!is_valid_pkg_name("foo?bar=1"));
        assert!(!is_valid_pkg_name("foo#frag"));
        assert!(!is_valid_pkg_name("foo%2fbar"));
        assert!(!is_valid_pkg_name("Express"));
        assert!(!is_valid_pkg_name("foo\0bar"));
        assert!(!is_valid_pkg_name(&"a".repeat(215)));
    }

    #[test]
    fn test_validate_tarball_url() {
        assert!(
            validate_tarball_url("https://registry.npmjs.org/lodash/-/lodash-4.17.21.tgz").is_ok()
        );
        assert!(validate_tarball_url("http://registry.npmjs.org/lodash.tgz").is_err());
        assert!(validate_tarball_url("https://user:pass@registry.npmjs.org/a.tgz").is_err());
        assert!(validate_tarball_url("https://localhost/a.tgz").is_err());
        assert!(validate_tarball_url("https://127.0.0.1/a.tgz").is_err());
        assert!(validate_tarball_url("https://169.254.169.254/latest/meta-data/").is_err());
        assert!(validate_tarball_url("https://10.0.0.1/a.tgz").is_err());
        assert!(validate_tarball_url("https://[::1]/a.tgz").is_err());
    }

    #[test]
    fn test_verify_tarball_integrity() {
        let payload = b"hello sailor tarball";
        let sha512_b64 = BASE64.encode(digest::digest(&digest::SHA512, payload).as_ref());
        let sha256_b64 = BASE64.encode(digest::digest(&digest::SHA256, payload).as_ref());
        let sha1_hex: String = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, payload)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();

        let ok_sri = DistInfo {
            tarball: "https://registry.npmjs.org/a.tgz".into(),
            integrity: Some(format!("sha512-{sha512_b64}")),
            shasum: None,
        };
        assert!(verify_tarball_integrity(payload, &ok_sri).is_ok());

        let ok_sha256 = DistInfo {
            tarball: "https://registry.npmjs.org/a.tgz".into(),
            integrity: Some(format!("sha256-{sha256_b64}")),
            shasum: None,
        };
        assert!(verify_tarball_integrity(payload, &ok_sha256).is_ok());

        let bad_sri = DistInfo {
            tarball: "https://registry.npmjs.org/a.tgz".into(),
            integrity: Some(format!("sha512-{sha512_b64}")),
            shasum: None,
        };
        assert!(verify_tarball_integrity(b"tampered", &bad_sri).is_err());

        let ok_shasum = DistInfo {
            tarball: "https://registry.npmjs.org/a.tgz".into(),
            integrity: None,
            shasum: Some(sha1_hex),
        };
        assert!(verify_tarball_integrity(payload, &ok_shasum).is_ok());

        let missing = DistInfo {
            tarball: "https://registry.npmjs.org/a.tgz".into(),
            integrity: None,
            shasum: None,
        };
        assert!(verify_tarball_integrity(payload, &missing).is_err());
    }

    pub fn build_targz(entries: &[(&str, &[u8], EntryType, u32)]) -> Vec<u8> {
        use flate2::{Compression, write::GzEncoder};
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut gz);
            for (path, data, etype, mode) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(*etype);
                header.set_mode(*mode);
                header.set_size(data.len() as u64);
                header.set_cksum();
                builder.append_data(&mut header, *path, *data).unwrap();
            }
            builder.finish().unwrap();
        }
        gz.finish().unwrap()
    }

    #[test]
    fn test_unpack_tarball_security() {
        let base = std::env::temp_dir().join(format!("sailor-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        let dest_ok = base.join("ok");
        let good_tgz = build_targz(&[(
            "package/bin/cli.js",
            b"#!/usr/bin/env node\n",
            EntryType::Regular,
            0o4755,
        )]);
        assert!(unpack_tarball_bytes(&good_tgz, &dest_ok).is_ok());
        assert!(dest_ok.join("bin/cli.js").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dest_ok.join("bin/cli.js"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o7777, 0o755);
        }

        let dest_bad = base.join("bad");
        let mut bad_tgz = Vec::new();
        {
            use flate2::{Compression, write::GzEncoder};
            let mut gz = GzEncoder::new(&mut bad_tgz, Compression::default());
            {
                let mut builder = tar::Builder::new(&mut gz);
                let mut header = tar::Header::new_gnu();
                header.set_size(4);
                header.set_mode(0o644);
                header.set_entry_type(EntryType::Regular);
                let raw_name = b"package/../../evil.txt";
                let h_bytes = header.as_mut_bytes();
                h_bytes[..raw_name.len()].copy_from_slice(raw_name);
                header.set_cksum();
                builder.append(&header, &b"evil"[..]).unwrap();
                builder.finish().unwrap();
            }
            gz.finish().unwrap();
        }
        assert!(unpack_tarball_bytes(&bad_tgz, &dest_bad).is_err());
        assert!(!dest_bad.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_link_bins_prevents_hijack_and_dir_link() {
        let base = std::env::temp_dir().join(format!("sailor-bins-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let bin_dir = base.join("node_modules/.bin");
        let pkg1 = base.join("node_modules/pkg1");
        let pkg2 = base.join("node_modules/pkg2");
        fs::create_dir_all(&pkg1).unwrap();
        fs::create_dir_all(&pkg2).unwrap();

        fs::write(pkg1.join("cli.js"), b"pkg1").unwrap();
        fs::write(
            pkg1.join("package.json"),
            r#"{"name":"pkg1","version":"1.0.0","bin":{"mycli":"./cli.js","dirbin":"."}}"#,
        )
        .unwrap();

        fs::write(pkg2.join("evil.js"), b"pkg2").unwrap();
        fs::write(
            pkg2.join("package.json"),
            r#"{"name":"pkg2","version":"1.0.0","bin":{"mycli":"./evil.js"}}"#,
        )
        .unwrap();

        link_bins(&pkg1, "pkg1", &bin_dir).unwrap();
        link_bins(&pkg2, "pkg2", &bin_dir).unwrap();

        assert!(!bin_dir.join("dirbin").exists());
        let content = fs::read_to_string(bin_dir.join("mycli")).unwrap();
        assert_eq!(content, "pkg1");

        let _ = fs::remove_dir_all(&base);
    }

    fn make_pkg_tgz(name: &str, version: &str, bin_name: Option<&str>) -> (Vec<u8>, String) {
        let pkg_json = if let Some(bin) = bin_name {
            format!(r#"{{"name":"{name}","version":"{version}","bin":{{"{bin}":"./cli.js"}}}}"#)
        } else {
            format!(r#"{{"name":"{name}","version":"{version}"}}"#)
        };
        let mut entries: Vec<(&str, &[u8], EntryType, u32)> = vec![(
            "package/package.json",
            pkg_json.as_bytes(),
            EntryType::Regular,
            0o644,
        )];
        if bin_name.is_some() {
            entries.push((
                "package/cli.js",
                b"#!/usr/bin/env node\nconsole.log('ok');\n",
                EntryType::Regular,
                0o755,
            ));
        }
        let bytes = build_targz(&entries);
        let sha512 = BASE64.encode(digest::digest(&digest::SHA512, &bytes).as_ref());
        (bytes, format!("sha512-{sha512}"))
    }

    #[test]
    fn test_e2e_conflict_nesting_lockfile_offline_and_prune() {
        let base = std::env::temp_dir().join(format!("sailor-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let proj = base.join("proj");
        let cache_dir = base.join("cache");
        fs::create_dir_all(&proj).unwrap();

        let (tgz_a, sri_a) = make_pkg_tgz("pkg-a", "1.0.0", Some("a-cli"));
        let (tgz_b, sri_b) = make_pkg_tgz("pkg-b", "1.0.0", None);
        let (tgz_s1, sri_s1) = make_pkg_tgz("shared", "1.2.0", None);
        let (tgz_s2, sri_s2) = make_pkg_tgz("shared", "2.1.0", None);

        let url = "https://registry.npmjs.org";
        let cache = DiskCache::at(cache_dir);
        cache.put_tarball(&sri_a, &tgz_a);
        cache.put_tarball(&sri_b, &tgz_b);
        cache.put_tarball(&sri_s1, &tgz_s1);
        cache.put_tarball(&sri_s2, &tgz_s2);

        cache.put_manifest(
            url,
            "pkg-a",
            format!(
                r#"{{"dist-tags":{{"latest":"1.0.0"}},"versions":{{"1.0.0":{{"version":"1.0.0","dependencies":{{"shared":"^1.0.0"}},"dist":{{"tarball":"{url}/tgz/pkg-a.tgz","integrity":"{sri_a}"}}}}}}}}"#
            )
            .as_bytes(),
        );
        cache.put_manifest(
            url,
            "pkg-b",
            format!(
                r#"{{"dist-tags":{{"latest":"1.0.0"}},"versions":{{"1.0.0":{{"version":"1.0.0","dependencies":{{"shared":"^2.0.0"}},"dist":{{"tarball":"{url}/tgz/pkg-b.tgz","integrity":"{sri_b}"}}}}}}}}"#
            )
            .as_bytes(),
        );
        cache.put_manifest(
            url,
            "shared",
            format!(
                r#"{{"dist-tags":{{"latest":"2.1.0"}},"versions":{{"1.2.0":{{"version":"1.2.0","dist":{{"tarball":"{url}/tgz/shared-1.tgz","integrity":"{sri_s1}"}}}},"2.1.0":{{"version":"2.1.0","dist":{{"tarball":"{url}/tgz/shared-2.tgz","integrity":"{sri_s2}"}}}}}}}}"#
            )
            .as_bytes(),
        );

        let mut opts = InstallOptions::from_env(&proj, Some(url));
        opts.cache = cache;
        opts.offline = true;
        opts.quiet = true;
        opts.ignore_scripts = true;

        let roots = vec![
            RootSpec {
                alias: "pkg-a".into(),
                pkg_name: "pkg-a".into(),
                range: "^1.0.0".into(),
                is_dev: false,
                is_optional: false,
            },
            RootSpec {
                alias: "pkg-b".into(),
                pkg_name: "pkg-b".into(),
                range: "^1.0.0".into(),
                is_dev: false,
                is_optional: false,
            },
            RootSpec {
                alias: "opt-missing".into(),
                pkg_name: "opt-missing".into(),
                range: "^1.0.0".into(),
                is_dev: false,
                is_optional: true,
            },
        ];

        let res = resolve_and_install(&proj, &roots, false, &opts).unwrap();
        assert_eq!(res.len(), 2);

        // Verify conflict nesting: shared@1.2.0 at root, shared@2.1.0 nested under pkg-b
        assert!(
            fs::symlink_metadata(proj.join("node_modules/pkg-a"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            fs::symlink_metadata(proj.join("node_modules/shared"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            fs::symlink_metadata(proj.join("node_modules/pkg-b/node_modules/shared"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let root_shared = PackageJson::load(&proj.join("node_modules/shared/package.json")).unwrap();
        assert_eq!(root_shared.version.as_deref(), Some("1.2.0"));
        let nested_shared =
            PackageJson::load(&proj.join("node_modules/pkg-b/node_modules/shared/package.json"))
                .unwrap();
        assert_eq!(nested_shared.version.as_deref(), Some("2.1.0"));
        assert!(proj.join("node_modules/.bin/a-cli").exists());
        assert!(proj.join(LOCKFILE_NAME).exists());

        // Test frozen-lockfile reinstall from cache after deleting node_modules
        fs::remove_dir_all(proj.join("node_modules")).unwrap();
        opts.frozen_lockfile = true;
        resolve_and_install(&proj, &roots, false, &opts).unwrap();
        assert!(proj.join("node_modules/pkg-a/package.json").exists());
        assert!(proj.join("node_modules/pkg-b/node_modules/shared/package.json").exists());

        // Test frozen-lockfile failure when package.json drifts
        let mut drifted_roots = roots.clone();
        drifted_roots.push(RootSpec {
            alias: "pkg-c".into(),
            pkg_name: "pkg-c".into(),
            range: "^1.0.0".into(),
            is_dev: false,
            is_optional: false,
        });
        assert!(resolve_and_install(&proj, &drifted_roots, false, &opts).is_err());

        // Test prune_orphans after removing pkg-a
        let mut pkg_json = PackageJson::default_for_dir("proj");
        pkg_json.dependencies.insert("pkg-b".into(), "^1.0.0".into());
        remove_path_if_exists(&proj.join("node_modules/pkg-a")).unwrap();
        let pruned = prune_orphans(&proj, &pkg_json).unwrap();
        assert!(pruned.iter().any(|p| p == "node_modules/pkg-a"));
        assert!(pruned.iter().any(|p| p == "node_modules/shared"));
        assert!(!proj.join("node_modules/.bin/a-cli").exists());

        let _ = fs::remove_dir_all(&base);
    }
}
