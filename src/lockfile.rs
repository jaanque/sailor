// Reads and writes `sailor.lock` for deterministic, reproducible package installations.
// Stores resolved versions, tarball URLs, integrity hashes, and dependency edges by install path.

use crate::config::DEFAULT_REGISTRY;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

pub const LOCKFILE_NAME: &str = "sailor.lock";
const MAX_LOCKFILE_BYTES: u64 = 50 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Lockfile {
    #[serde(rename = "lockfileVersion")]
    pub lockfile_version: u32,
    #[serde(default)]
    pub packages: BTreeMap<String, LockedPackage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockedPackage {
    #[serde(rename = "v", alias = "version")]
    pub version: String,
    #[serde(
        rename = "r",
        alias = "resolved",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub resolved: Option<String>,
    #[serde(
        rename = "i",
        alias = "integrity",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub integrity: Option<String>,
    #[serde(
        rename = "s",
        alias = "shasum",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub shasum: Option<String>,
    #[serde(
        rename = "d",
        alias = "dependencies",
        default,
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub dependencies: BTreeMap<String, String>,
    #[serde(
        rename = "od",
        alias = "optionalDependencies",
        default,
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub optional_dependencies: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub dev: bool,
    #[serde(rename = "opt", alias = "optional", default, skip_serializing_if = "is_false")]
    pub optional: bool,
}

pub fn standard_tarball_url(registry: &str, pkg_name: &str, version: &str) -> String {
    let unscoped = pkg_name.rsplit('/').next().unwrap_or(pkg_name);
    format!("{registry}/{pkg_name}/-/{unscoped}-{version}.tgz")
}

impl LockedPackage {
    pub fn resolved_url(&self, rel_path: &str) -> String {
        if let Some(url) = &self.resolved {
            return url.clone();
        }
        let pkg_name = rel_path.rsplit("node_modules/").next().unwrap_or(rel_path);
        standard_tarball_url(DEFAULT_REGISTRY, pkg_name, &self.version)
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Lockfile {
    pub fn new() -> Self {
        Self {
            lockfile_version: 1,
            packages: BTreeMap::new(),
        }
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let file =
            File::open(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let meta = file
            .metadata()
            .map_err(|e| format!("failed to stat {}: {e}", path.display()))?;
        if meta.len() > MAX_LOCKFILE_BYTES {
            return Err(format!("{} exceeds maximum allowed size", path.display()));
        }
        let mut lock: Self =
            serde_json::from_reader(BufReader::new(file.take(MAX_LOCKFILE_BYTES + 1)))
                .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
        lock.packages = lock
            .packages
            .into_iter()
            .map(|(k, v)| {
                let norm = if k.starts_with("node_modules/") {
                    k
                } else {
                    format!("node_modules/{k}")
                };
                (norm, v)
            })
            .collect();
        Ok(lock)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let tmp = path.with_extension("lock.tmp");
        let file = File::create(&tmp)
            .map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
        let mut writer = BufWriter::new(file);

        // Write valid JSON with strictly 1 compact line per package for small size and clean git diffs.
        writeln!(writer, "{{\n  \"lockfileVersion\": {},\n  \"packages\": {{", self.lockfile_version)
            .map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;

        let total = self.packages.len();
        for (idx, (pkg_path, pkg)) in self.packages.iter().enumerate() {
            let short_key = pkg_path.strip_prefix("node_modules/").unwrap_or(pkg_path);
            let key_json = serde_json::to_string(short_key)
                .map_err(|e| format!("failed to serialize lockfile key: {e}"))?;
            let val_json = serde_json::to_string(pkg)
                .map_err(|e| format!("failed to serialize lockfile entry: {e}"))?;
            let comma = if idx + 1 < total { "," } else { "" };
            writeln!(writer, "    {key_json}:{val_json}{comma}")
                .map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
        }

        writeln!(writer, "  }}\n}}")
            .and_then(|()| writer.flush())
            .map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, path)
            .map_err(|e| format!("failed to save {}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compact_lockfile_roundtrip_and_one_line_per_pkg() {
        let base = std::env::temp_dir().join(format!("sailor-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let path = base.join(LOCKFILE_NAME);

        let mut lock = Lockfile::new();
        let mut deps = BTreeMap::new();
        deps.insert("b".into(), "^1.0.0".into());
        lock.packages.insert(
            "node_modules/a".into(),
            LockedPackage {
                version: "1.0.0".into(),
                resolved: None,
                integrity: Some("sha512-abc".into()),
                shasum: None,
                dependencies: deps,
                optional_dependencies: BTreeMap::new(),
                dev: false,
                optional: false,
            },
        );
        lock.packages.insert(
            "node_modules/b".into(),
            LockedPackage {
                version: "1.2.3".into(),
                resolved: None,
                integrity: Some("sha512-def".into()),
                shasum: None,
                dependencies: BTreeMap::new(),
                optional_dependencies: BTreeMap::new(),
                dev: true,
                optional: false,
            },
        );

        lock.save(&path).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        // 3 header lines + 2 package lines + 2 closing lines = 7 lines total
        assert_eq!(raw.lines().count(), 7);
        assert!(raw.contains(r#""a":{"v":"1.0.0""#));
        assert!(!raw.contains("node_modules/"));

        let loaded = Lockfile::load(&path).unwrap();
        assert_eq!(loaded.packages["node_modules/a"].version, "1.0.0");
        assert!(loaded.packages["node_modules/b"].dev);

        let _ = fs::remove_dir_all(&base);
    }
}
