// Local disk cache and content-addressed global store for npm manifests and packages.
// Unpacks packages once into `~/.cache/sailor/store/` and links them via clonefile/hardlink/copy.

use ring::digest;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

const MANIFEST_TTL: Duration = Duration::from_secs(300);
static STORE_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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

    pub fn store_dir(&self, key: &str) -> PathBuf {
        self.root.join("store").join(hex_key(key))
    }

    pub fn get_manifest(&self, registry: &str, pkg: &str, offline: bool) -> Option<Vec<u8>> {
        let path = self
            .root
            .join("manifests")
            .join(format!("{}.json", hex_key(&format!("{registry}/{pkg}"))));
        let meta = fs::metadata(&path).ok()?;
        if !offline
            && let Ok(modified) = meta.modified()
            && SystemTime::now()
                .duration_since(modified)
                .unwrap_or(MANIFEST_TTL)
                > MANIFEST_TTL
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

    pub fn tarball_path_if_exists(&self, key: &str) -> Option<PathBuf> {
        let path = self
            .root
            .join("tarballs")
            .join(format!("{}.tgz", hex_key(key)));
        path.exists().then_some(path)
    }

    #[cfg(test)]
    pub fn put_tarball(&self, key: &str, bytes: &[u8]) {
        let dir = self.root.join("tarballs");
        if fs::create_dir_all(&dir).is_ok() {
            let path = dir.join(format!("{}.tgz", hex_key(key)));
            let _ = fs::write(path, bytes);
        }
    }
}

#[cfg(target_os = "macos")]
fn try_clonefile(src: &Path, dst: &Path) -> bool {
    use std::ffi::{CString, c_char, c_int};
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" {
        fn clonefile(src: *const c_char, dst: *const c_char, flags: u32) -> c_int;
    }
    let Ok(c_src) = CString::new(src.as_os_str().as_bytes()) else {
        return false;
    };
    let Ok(c_dst) = CString::new(dst.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0) == 0 }
}

#[cfg(not(target_os = "macos"))]
fn try_clonefile(_src: &Path, _dst: &Path) -> bool {
    false
}

fn link_or_copy_file(src: &Path, dst: &Path) -> Result<(), String> {
    if try_clonefile(src, dst) {
        return Ok(());
    }
    if fs::hard_link(src, dst).is_ok() {
        return Ok(());
    }
    fs::copy(src, dst)
        .map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))?;
    if let Ok(meta) = fs::metadata(src) {
        let _ = fs::set_permissions(dst, meta.permissions());
    }
    Ok(())
}

fn copy_tree_linked(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    let entries = fs::read_dir(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry {}: {e}", src.display()))?;
        let name = entry.file_name();
        if name == ".sailor-ready" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let ty = entry
            .file_type()
            .map_err(|e| format!("stat {}: {e}", src_path.display()))?;
        if ty.is_dir() {
            copy_tree_linked(&src_path, &dst_path)?;
        } else if ty.is_file() {
            link_or_copy_file(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

/// Links or clones a cached store directory into `dest` atomically.
pub fn materialize_from_store(store_dir: &Path, dest: &Path) -> Result<(), String> {
    let parent = dest
        .parent()
        .ok_or_else(|| format!("invalid destination path: {}", dest.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;

    let tmp_id = STORE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = parent.join(format!(".sailor-link-{}-{tmp_id}", std::process::id()));
    if tmp_dir.exists() {
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    if let Err(e) = copy_tree_linked(store_dir, &tmp_dir) {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(e);
    }

    if dest.exists() {
        let _ = fs::remove_dir_all(dest);
    }
    if let Err(e) = fs::rename(&tmp_dir, dest) {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(format!("materialize {}: {e}", dest.display()));
    }
    Ok(())
}

/// Creates a single directory symlink `dest -> store_dir` so `node_modules/<pkg>`
/// points directly to the central store without duplicating files.
pub fn link_dir_to_store(store_dir: &Path, dest: &Path) -> Result<(), String> {
    let parent = dest
        .parent()
        .ok_or_else(|| format!("invalid destination path: {}", dest.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;

    match fs::symlink_metadata(dest) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || meta.is_file() {
                fs::remove_file(dest).map_err(|e| format!("remove {}: {e}", dest.display()))?;
            } else {
                fs::remove_dir_all(dest).map_err(|e| format!("clean {}: {e}", dest.display()))?;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("stat {}: {e}", dest.display())),
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(store_dir, dest)
            .map_err(|e| format!("symlink {} -> {}: {e}", dest.display(), store_dir.display()))
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(store_dir, dest)
            .map_err(|e| format!("symlink {} -> {}: {e}", dest.display(), store_dir.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_materialize_from_store() {
        let base = env::temp_dir().join(format!("sailor-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let src = base.join("store/pkg");
        let dst = base.join("proj/node_modules/pkg");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join(".sailor-ready"), b"").unwrap();
        fs::write(src.join("index.js"), b"module.exports = 42;").unwrap();
        fs::write(src.join("sub/a.txt"), b"hello").unwrap();

        materialize_from_store(&src, &dst).unwrap();
        assert_eq!(
            fs::read_to_string(dst.join("index.js")).unwrap(),
            "module.exports = 42;"
        );
        assert_eq!(fs::read_to_string(dst.join("sub/a.txt")).unwrap(), "hello");
        assert!(!dst.join(".sailor-ready").exists());

        let _ = fs::remove_dir_all(&base);
    }
}
