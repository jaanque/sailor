// Safe tarball extraction, streaming store population, and path cleanup.

use super::http::download_and_verify_tarball_to_file;
use super::security::verify_tarball_reader;
use super::{DistInfo, InstallOptions, MAX_TAR_ENTRIES, MAX_UNPACKED_BYTES, TMP_COUNTER};
use flate2::read::GzDecoder;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use tar::{Archive, EntryType};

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
pub(super) fn unpack_tarball_bytes(bytes: &[u8], dest: &Path) -> Result<(), String> {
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

pub(super) fn fetch_and_extract_tarball(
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
            let f1 =
                File::open(&tgz_path).map_err(|e| format!("open {}: {e}", tgz_path.display()))?;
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
