use crate::package::PackageJson;
use crate::semver;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use flate2::read::GzDecoder;
use ring::digest;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, Cursor, Read};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tar::{Archive, EntryType};
use url::{Host, Url};

const REGISTRY: &str = "https://registry.npmjs.org";
const MAX_MANIFEST_BYTES: u64 = 50 * 1024 * 1024;
const MAX_TARBALL_BYTES: u64 = 100 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_TAR_ENTRIES: usize = 50_000;
const MAX_REDIRECTS: usize = 3;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn is_valid_pkg_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('.')
        && !seg.starts_with('_')
        && !seg.contains("..")
        && seg
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.'))
}

/// Validates an npm package name strictly to prevent path traversal, URL injection, or malformed paths.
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

#[derive(Debug, Deserialize)]
struct RegistryManifest {
    #[serde(rename = "dist-tags", default)]
    dist_tags: HashMap<String, String>,
    #[serde(default)]
    versions: HashMap<String, VersionInfo>,
}

#[derive(Debug, Deserialize)]
struct VersionInfo {
    version: String,
    #[serde(default)]
    dependencies: BTreeMap<String, String>,
    dist: DistInfo,
}

#[derive(Debug, Deserialize)]
struct DistInfo {
    tarball: String,
    #[serde(default)]
    integrity: Option<String>,
    #[serde(default)]
    shasum: Option<String>,
}

/// Splits a package spec like `lodash@^4.17.0` or `@types/node@20` into `(name, range)`.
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

fn fetch_manifest(
    agent: &ureq::Agent,
    cache: &mut HashMap<String, RegistryManifest>,
    name: &str,
) -> Result<(), String> {
    if !is_valid_pkg_name(name) {
        return Err(format!("invalid package name '{name}'"));
    }
    if cache.contains_key(name) {
        return Ok(());
    }
    let url = format!("{REGISTRY}/{name}");
    let resp = agent
        .get(&url)
        .set("Accept", "application/vnd.npm.install-v1+json")
        .call()
        .map_err(|e| format!("GET {url} failed: {e}"))?;
    let mut body = Vec::new();
    resp.into_reader()
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|e| format!("read {url} failed: {e}"))?;
    if body.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!("manifest from {url} exceeds maximum allowed size"));
    }
    let manifest: RegistryManifest = serde_json::from_slice(&body)
        .map_err(|e| format!("invalid JSON from {url}: {e}"))?;
    cache.insert(name.to_string(), manifest);
    Ok(())
}

fn resolve_version<'a>(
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
        return Err(format!("refusing tarball URL with embedded credentials: {raw}"));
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

fn verify_tarball_integrity(bytes: &[u8], dist: &DistInfo) -> Result<(), String> {
    if let Some(integrity) = &dist.integrity {
        let mut verified = false;
        let mut saw_supported = false;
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
            saw_supported = true;
            let expected = BASE64
                .decode(b64)
                .map_err(|e| format!("invalid base64 in integrity '{integrity}': {e}"))?;
            let actual = digest::digest(algorithm, bytes);
            if actual.as_ref() != expected.as_slice() {
                return Err(format!(
                    "integrity check failed for {alg}: tarball digest mismatch"
                ));
            }
            verified = true;
            break;
        }
        if !saw_supported {
            return Err(format!(
                "unsupported integrity algorithm in '{integrity}'"
            ));
        }
        if verified {
            return Ok(());
        }
    }

    if let Some(shasum) = &dist.shasum {
        let expected = decode_hex_sha1(shasum)?;
        let actual = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, bytes);
        if actual.as_ref() != expected.as_slice() {
            return Err("shasum check failed: tarball SHA-1 mismatch".into());
        }
        return Ok(());
    }

    Err("refusing package without dist.integrity or dist.shasum".into())
}

fn download_tarball(agent: &ureq::Agent, raw_url: &str) -> Result<Vec<u8>, String> {
    let mut current = validate_tarball_url(raw_url)?;
    for _ in 0..=MAX_REDIRECTS {
        let resp = agent
            .get(current.as_str())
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
        let mut bytes = Vec::new();
        resp.into_reader()
            .take(MAX_TARBALL_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("read tarball {current} failed: {e}"))?;
        if bytes.len() as u64 > MAX_TARBALL_BYTES {
            return Err(format!("tarball {current} exceeds maximum allowed size"));
        }
        return Ok(bytes);
    }
    Err(format!("too many redirects downloading {raw_url}"))
}

fn sanitize_tar_rel_path(raw_path: &Path) -> Result<Option<PathBuf>, String> {
    let mut comps = raw_path
        .components()
        .skip_while(|c| matches!(c, Component::CurDir));
    // Strip the leading `package/` component.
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

fn remove_path_if_exists(path: &Path) -> Result<(), String> {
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

fn unpack_tarball_bytes(bytes: &[u8], dest: &Path) -> Result<(), String> {
    let parent = dest
        .parent()
        .ok_or_else(|| format!("invalid destination path: {}", dest.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;

    let tmp_id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = parent.join(format!(".sailor-tmp-{}-{tmp_id}", std::process::id()));
    remove_path_if_exists(&tmp_dir)?;
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("mkdir {}: {e}", tmp_dir.display()))?;

    let result = unpack_into_dir(bytes, &tmp_dir);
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

fn unpack_into_dir(bytes: &[u8], tmp_dir: &Path) -> Result<(), String> {
    let gz = GzDecoder::new(Cursor::new(bytes));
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

fn extract_tarball(agent: &ureq::Agent, dist: &DistInfo, dest: &Path) -> Result<(), String> {
    let bytes = download_tarball(agent, &dist.tarball)?;
    verify_tarball_integrity(&bytes, dist)?;
    unpack_tarball_bytes(&bytes, dest)
}

fn is_safe_bin_name(cmd: &str) -> bool {
    if cmd.is_empty()
        || cmd.starts_with('-')
        || cmd.contains('\0')
        || cmd.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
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
            symlink(&canon_target, &link_path)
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

/// Installs all `(name, range)` roots and their transitive dependencies into `node_modules/`.
/// Returns the resolved version for each root package.
pub fn install_packages(
    root_dir: &Path,
    roots: &[(String, String)],
) -> Result<Vec<(String, String)>, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .redirects(0)
        .build();
    let mut cache: HashMap<String, RegistryManifest> = HashMap::new();
    let mut queue: VecDeque<(String, String)> = roots.iter().cloned().collect();
    let mut installed: HashSet<String> = HashSet::new();
    let mut resolved_roots = Vec::new();

    let node_modules = root_dir.join("node_modules");
    let bin_dir = node_modules.join(".bin");

    while let Some((name, range)) = queue.pop_front() {
        if installed.contains(&name) {
            continue;
        }
        fetch_manifest(&agent, &mut cache, &name)?;
        let manifest = &cache[&name];
        let info = resolve_version(manifest, Some(&range))?;
        let version = info.version.clone();
        let dist = &info.dist;
        let deps: Vec<(String, String)> = info
            .dependencies
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        let pkg_dir = node_modules.join(&name);
        let already_same = pkg_dir.join("package.json").exists()
            && PackageJson::load(&pkg_dir.join("package.json"))
                .ok()
                .and_then(|p| p.version)
                .as_deref()
                == Some(version.as_str());

        if !already_same {
            println!("+ {name}@{version}");
            extract_tarball(&agent, dist, &pkg_dir)?;
            link_bins(&pkg_dir, &name, &bin_dir)?;
        }

        installed.insert(name.clone());
        if roots.iter().any(|(r, _)| r == &name) {
            resolved_roots.push((name, version));
        }

        for (dep_name, dep_range) in deps {
            if !installed.contains(&dep_name) {
                queue.push_back((dep_name, dep_range));
            }
        }
    }

    Ok(resolved_roots)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_spec() {
        assert_eq!(parse_spec("lodash"), ("lodash", None));
        assert_eq!(parse_spec("lodash@^4.17.0"), ("lodash", Some("^4.17.0")));
        assert_eq!(parse_spec("@types/node"), ("@types/node", None));
        assert_eq!(
            parse_spec("@types/node@20.0.0"),
            ("@types/node", Some("20.0.0"))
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

    fn build_targz(entries: &[(&str, &[u8], EntryType, u32)]) -> Vec<u8> {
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

        // Legitimate archive with setuid bit (0o4755) should strip setuid.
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

        // Archive with path traversal should fail and not create dest.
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

        // Directory bin "." must not be linked.
        assert!(!bin_dir.join("dirbin").exists());
        // Existing binary from pkg1 must not be hijacked by pkg2.
        let content = fs::read_to_string(bin_dir.join("mycli")).unwrap();
        assert_eq!(content, "pkg1");

        let _ = fs::remove_dir_all(&base);
    }
}
