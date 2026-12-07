use crate::package::PackageJson;
use crate::semver;
use flate2::read::GzDecoder;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tar::Archive;

const REGISTRY: &str = "https://registry.npmjs.org";

/// Validates an npm package name to prevent path traversal or malformed URLs.
pub fn is_valid_pkg_name(name: &str) -> bool {
    if name.is_empty() || name.contains('\\') || name.contains("..") || name.starts_with('/') {
        return false;
    }
    let parts: Vec<&str> = name.split('/').collect();
    match parts.as_slice() {
        [pkg] => !pkg.is_empty() && !pkg.starts_with('.'),
        [scope, pkg] => {
            scope.starts_with('@') && scope.len() > 1 && !pkg.is_empty() && !pkg.starts_with('.')
        }
        _ => false,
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
    let manifest: RegistryManifest = serde_json::from_reader(resp.into_reader())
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

fn extract_tarball(agent: &ureq::Agent, url: &str, dest: &Path) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err(format!("refusing non-HTTPS tarball URL: {url}"));
    }
    if dest.exists() {
        fs::remove_dir_all(dest).map_err(|e| format!("clean {}: {e}", dest.display()))?;
    }
    fs::create_dir_all(dest).map_err(|e| format!("mkdir {}: {e}", dest.display()))?;

    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("download {url} failed: {e}"))?;

    let gz = GzDecoder::new(resp.into_reader());
    let mut archive = Archive::new(gz);
    let entries = archive
        .entries()
        .map_err(|e| format!("read tar {url}: {e}"))?;

    for entry in entries {
        let mut entry = entry.map_err(|e| format!("tar entry error: {e}"))?;
        let raw_path = entry
            .path()
            .map_err(|e| format!("tar path error: {e}"))?
            .into_owned();
        // Strip the leading `package/` component and guard against path traversal.
        let rel: PathBuf = raw_path.components().skip(1).collect();
        if rel.as_os_str().is_empty()
            || rel.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            continue;
        }
        let target = dest.join(&rel);
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(&target).map_err(|e| format!("mkdir {}: {e}", target.display()))?;
        } else if entry.header().entry_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
            entry
                .unpack(&target)
                .map_err(|e| format!("unpack {}: {e}", target.display()))?;
        }
    }
    Ok(())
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
        let mut cmd_components = Path::new(&cmd).components();
        if !matches!(
            (cmd_components.next(), cmd_components.next()),
            (Some(Component::Normal(_)), None)
        ) {
            continue;
        }
        let target = pkg_dir.join(rel.trim_start_matches("./"));
        let Ok(canon_target) = fs::canonicalize(&target) else {
            continue;
        };
        if !canon_target.starts_with(&canon_pkg_dir) {
            continue;
        }
        let link_path = bin_dir.join(&cmd);
        if link_path.exists() {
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
        let tarball = info.dist.tarball.clone();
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
            extract_tarball(&agent, &tarball, &pkg_dir)?;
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
        assert!(!is_valid_pkg_name("../etc"));
        assert!(!is_valid_pkg_name("/etc/passwd"));
        assert!(!is_valid_pkg_name(".hidden"));
        assert!(!is_valid_pkg_name("@scope/a/b"));
    }
}
