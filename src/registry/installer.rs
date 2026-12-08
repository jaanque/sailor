// Concurrent package materialization (depth-grouped), `.bin` linking, and install scripts.

use super::CONCURRENCY;
use super::bins::{cleanup_broken_bins, link_bins, run_package_install_scripts};
use super::tarball::fetch_and_extract_tarball;
use super::types::{DistInfo, InstallOptions};
use crate::lockfile::LockedPackage;
use crate::package::PackageJson;
use crate::ui;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) fn materialize_packages(
    agent: &ureq::Agent,
    root_dir: &Path,
    lock_packages: &BTreeMap<String, LockedPackage>,
    options: &InstallOptions,
) -> Result<(), String> {
    let mut to_install: Vec<(String, LockedPackage, PathBuf)> = Vec::new();
    for (rel_path, locked) in lock_packages {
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

    let mut parents_with_nested: HashSet<String> = HashSet::new();
    for rel_path in lock_packages.keys() {
        if let Some((parent, _)) = rel_path.rsplit_once("/node_modules/") {
            parents_with_nested.insert(parent.to_string());
        }
    }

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
                                agent,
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
    Ok(())
}
