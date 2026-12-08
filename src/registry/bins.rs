// Links package binaries into `node_modules/.bin` and runs lifecycle install scripts.

use crate::package::PackageJson;
use serde_json::Value;
use std::env;
use std::fs;
use std::path::{Component, Path};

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

pub(super) fn link_bins(pkg_dir: &Path, pkg_name: &str, bin_dir: &Path) -> Result<(), String> {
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

pub(super) fn run_package_install_scripts(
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
