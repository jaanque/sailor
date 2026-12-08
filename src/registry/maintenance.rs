// Orphan dependency pruning and outdated package checking.

use super::bins::cleanup_broken_bins;
use super::http::{fetch_manifest_uncached, make_agent, prefetch_manifests};
use super::tarball::remove_path_if_exists;
use super::types::{InstallOptions, OutdatedEntry, parse_dep_spec, resolve_version};
use crate::lockfile::{LOCKFILE_NAME, Lockfile};
use crate::package::PackageJson;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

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
        let wanted = resolve_version(manifest, Some(&range))
            .map(|v| v.version.clone())
            .unwrap_or_else(|_| "?".into());
        let latest = resolve_version(manifest, Some("latest"))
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
