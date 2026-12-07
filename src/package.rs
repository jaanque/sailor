// Reads, writes, and initializes `package.json` manifests with a size cap.
// Preserves unknown fields so existing project metadata is not lost.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const MAX_PACKAGE_JSON_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PackageJson {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scripts: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dependencies: BTreeMap<String, String>,
    #[serde(
        rename = "devDependencies",
        default,
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub dev_dependencies: BTreeMap<String, String>,
    #[serde(
        rename = "peerDependencies",
        default,
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub peer_dependencies: BTreeMap<String, String>,
    #[serde(
        rename = "optionalDependencies",
        default,
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub optional_dependencies: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub os: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cpu: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl PackageJson {
    pub fn load(path: &Path) -> Result<Self, String> {
        let file = File::open(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let mut content = String::new();
        file.take(MAX_PACKAGE_JSON_BYTES + 1)
            .read_to_string(&mut content)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        if content.len() as u64 > MAX_PACKAGE_JSON_BYTES {
            return Err(format!("{} exceeds maximum allowed size", path.display()));
        }
        serde_json::from_str(&content)
            .map_err(|e| format!("failed to parse {}: {e}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize package.json: {e}"))?;
        fs::write(path, format!("{json}\n"))
            .map_err(|e| format!("failed to write {}: {e}", path.display()))
    }

    pub fn default_for_dir(dir_name: &str) -> Self {
        let mut scripts = BTreeMap::new();
        scripts.insert(
            "test".into(),
            "echo \"Error: no test specified\" && exit 1".into(),
        );
        Self {
            name: Some(dir_name.to_string()),
            version: Some("1.0.0".into()),
            scripts,
            ..Default::default()
        }
    }
}
