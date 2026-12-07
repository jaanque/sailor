// Local disk cache for npm manifests and verified tarballs.
// Supports offline mode (`--offline`) and avoids redundant network downloads.

use ring::digest;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

const MANIFEST_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
pub struct DiskCache {
    root: PathBuf,
}

fn hex_key(input: &str) -> String {
    let d = digest::digest(&digest::SHA256, input.as_bytes());
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

impl DiskCache {
    pub fn default_dir() -> Self {
        let root = env::var_os("SAILOR_CACHE_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                env::var_os("HOME")
                    .or_else(|| env::var_os("USERPROFILE"))
                    .map(|h| PathBuf::from(h).join(".cache").join("sailor"))
            })
            .unwrap_or_else(|| env::temp_dir().join("sailor-cache"));
        Self { root }
    }

    #[allow(dead_code)]
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn get_manifest(&self, registry: &str, pkg: &str, offline: bool) -> Option<Vec<u8>> {
        let path = self
            .root
            .join("manifests")
            .join(format!("{}.json", hex_key(&format!("{registry}/{pkg}"))));
        let meta = fs::metadata(&path).ok()?;
        if !offline
            && let Ok(modified) = meta.modified()
            && SystemTime::now().duration_since(modified).unwrap_or(MANIFEST_TTL) > MANIFEST_TTL
        {
            return None;
        }
        fs::read(&path).ok()
    }

    pub fn put_manifest(&self, registry: &str, pkg: &str, bytes: &[u8]) {
        let dir = self.root.join("manifests");
        if fs::create_dir_all(&dir).is_ok() {
            let path = dir.join(format!("{}.json", hex_key(&format!("{registry}/{pkg}"))));
            let _ = fs::write(path, bytes);
        }
    }

    pub fn get_tarball(&self, key: &str) -> Option<Vec<u8>> {
        let path = self
            .root
            .join("tarballs")
            .join(format!("{}.tgz", hex_key(key)));
        fs::read(&path).ok()
    }

    pub fn put_tarball(&self, key: &str, bytes: &[u8]) {
        let dir = self.root.join("tarballs");
        if fs::create_dir_all(&dir).is_ok() {
            let path = dir.join(format!("{}.tgz", hex_key(key)));
            let _ = fs::write(path, bytes);
        }
    }
}
