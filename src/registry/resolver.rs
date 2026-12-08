// Dependency graph resolution, conflict nesting, and lockfile verification.

use super::http::{fetch_manifest_uncached, make_agent, prefetch_manifests};
use super::installer::materialize_packages;
use super::types::{
    InstallOptions, RegistryManifest, RootSpec, current_npm_cpu, current_npm_os,
    matches_platform, parse_dep_spec, resolve_version,
};
use crate::config::DEFAULT_REGISTRY;
use crate::lockfile::{LOCKFILE_NAME, LockedPackage, Lockfile, standard_tarball_url};
use crate::semver;
use crate::ui;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;

fn find_satisfying_ancestor(
    resolved: &BTreeMap<String, LockedPackage>,
    parent_rel: &str,
    alias: &str,
    range: &str,
) -> Option<String> {
    let mut cur = parent_rel.to_string();
    loop {
        let candidate = if cur.is_empty() {
            format!("node_modules/{alias}")
        } else {
            format!("{cur}/node_modules/{alias}")
        };
        if let Some(pkg) = resolved.get(&candidate)
            && semver::matches(range, &pkg.version)
        {
            return Some(candidate);
        }
        if cur.is_empty() {
            break;
        }
        if let Some(idx) = cur.rfind("/node_modules/") {
            cur.truncate(idx);
        } else {
            cur.clear();
        }
    }
    None
}

fn lockfile_satisfies_roots(lock: &Lockfile, roots: &[RootSpec]) -> bool {
    roots.iter().all(|r| {
        let key = format!("node_modules/{}", r.alias);
        match lock.packages.get(&key) {
            Some(locked) => semver::matches(&r.range, &locked.version),
            None => r.is_optional,
        }
    })
}

pub fn resolve_and_install(
    root_dir: &Path,
    roots: &[RootSpec],
    force_resolve: bool,
    options: &InstallOptions,
) -> Result<Vec<(String, String)>, String> {
    let lock_path = root_dir.join(LOCKFILE_NAME);
    let existing_lock = if lock_path.exists() {
        Some(Lockfile::load(&lock_path)?)
    } else {
        None
    };

    if options.frozen_lockfile {
        let Some(ref lock) = existing_lock else {
            return Err("missing sailor.lock with --frozen-lockfile".into());
        };
        if !lockfile_satisfies_roots(lock, roots) {
            return Err("sailor.lock is out of sync with package.json (--frozen-lockfile)".into());
        }
    }

    let use_lock = !force_resolve
        && existing_lock
            .as_ref()
            .is_some_and(|l| lockfile_satisfies_roots(l, roots));

    let agent = make_agent();
    let mut lock_packages: BTreeMap<String, LockedPackage> = BTreeMap::new();
    let mut resolved_roots: Vec<(String, String)> = Vec::new();
    let mut peer_checks: Vec<(String, String, String)> = Vec::new();

    if use_lock {
        let lock = existing_lock.unwrap();
        for (path, pkg) in lock.packages {
            if options.production && pkg.dev {
                continue;
            }
            lock_packages.insert(path, pkg);
        }
        for r in roots {
            if let Some(locked) = lock_packages.get(&format!("node_modules/{}", r.alias)) {
                resolved_roots.push((r.alias.clone(), locked.version.clone()));
            }
        }
    } else {
        let mut manifest_cache: HashMap<String, RegistryManifest> = HashMap::new();
        let mut queue: VecDeque<(String, String, String, String, bool, bool)> = roots
            .iter()
            .map(|r| {
                (
                    String::new(),
                    r.alias.clone(),
                    r.pkg_name.clone(),
                    r.range.clone(),
                    r.is_dev,
                    r.is_optional,
                )
            })
            .collect();

        while !queue.is_empty() {
            let frontier_names: Vec<String> = queue
                .iter()
                .map(|(_, _, pkg_name, _, _, _)| pkg_name.clone())
                .collect();
            prefetch_manifests(&agent, &mut manifest_cache, &frontier_names, options);

            let batch_len = queue.len();
            for _ in 0..batch_len {
                let Some((parent_rel, alias, pkg_name, range, is_dev, is_optional)) =
                    queue.pop_front()
                else {
                    break;
                };

                if parent_rel.is_empty() && options.production && is_dev {
                    continue;
                }

                if !parent_rel.is_empty()
                    && find_satisfying_ancestor(&lock_packages, &parent_rel, &alias, &range)
                        .is_some()
                {
                    continue;
                }

                let top_key = format!("node_modules/{alias}");
                let install_key = if !lock_packages.contains_key(&top_key) || parent_rel.is_empty() {
                    top_key
                } else {
                    format!("{parent_rel}/node_modules/{alias}")
                };

                if lock_packages.contains_key(&install_key) && !parent_rel.is_empty() {
                    continue;
                }

                if !manifest_cache.contains_key(&pkg_name) {
                    match fetch_manifest_uncached(&agent, &pkg_name, options) {
                        Ok(m) => {
                            manifest_cache.insert(pkg_name.clone(), m);
                        }
                        Err(e) => {
                            if is_optional {
                                if options.verbose {
                                    eprintln!("warning: skipping optional package '{pkg_name}': {e}");
                                }
                                continue;
                            }
                            return Err(e);
                        }
                    }
                }

                let manifest = &manifest_cache[&pkg_name];
                let info = match resolve_version(manifest, Some(&range)) {
                    Ok(i) => i,
                    Err(e) => {
                        if is_optional {
                            if options.verbose {
                                eprintln!("warning: skipping optional package '{pkg_name}': {e}");
                            }
                            continue;
                        }
                        return Err(e);
                    }
                };

                if !matches_platform(info) {
                    if is_optional {
                        if options.verbose {
                            eprintln!(
                                "warning: skipping optional package '{pkg_name}@{}' (platform mismatch)",
                                info.version
                            );
                        }
                        continue;
                    }
                    return Err(format!(
                        "package '{pkg_name}@{}' is incompatible with current platform ({}/{})",
                        info.version,
                        current_npm_os(),
                        current_npm_cpu()
                    ));
                }

                if let Some(dep_msg) = &info.deprecated
                    && !options.quiet
                {
                    ui::warn(&format!("deprecated {pkg_name}@{}: {dep_msg}", info.version));
                }

                for (peer_name, peer_range) in &info.peer_dependencies {
                    peer_checks.push((
                        format!("{pkg_name}@{}", info.version),
                        peer_name.clone(),
                        peer_range.clone(),
                    ));
                }

                if parent_rel.is_empty() {
                    resolved_roots.push((alias.clone(), info.version.clone()));
                }

                let resolved = if alias == pkg_name
                    && info.dist.tarball
                        == standard_tarball_url(DEFAULT_REGISTRY, &pkg_name, &info.version)
                {
                    None
                } else {
                    Some(info.dist.tarball.clone())
                };
                let shasum = if info.dist.integrity.is_some() {
                    None
                } else {
                    info.dist.shasum.clone()
                };
                let locked = LockedPackage {
                    version: info.version.clone(),
                    resolved,
                    integrity: info.dist.integrity.clone(),
                    shasum,
                    dependencies: info.dependencies.clone(),
                    optional_dependencies: info.optional_dependencies.clone(),
                    dev: is_dev,
                    optional: is_optional,
                };
                lock_packages.insert(install_key.clone(), locked);

                for (dep_alias, dep_spec) in &info.dependencies {
                    let (dep_real, dep_range) = parse_dep_spec(dep_alias, dep_spec);
                    queue.push_back((
                        install_key.clone(),
                        dep_alias.clone(),
                        dep_real,
                        dep_range,
                        is_dev,
                        is_optional,
                    ));
                }
                for (dep_alias, dep_spec) in &info.optional_dependencies {
                    let (dep_real, dep_range) = parse_dep_spec(dep_alias, dep_spec);
                    queue.push_back((
                        install_key.clone(),
                        dep_alias.clone(),
                        dep_real,
                        dep_range,
                        is_dev,
                        true,
                    ));
                }
            }
        }

        if !options.frozen_lockfile && !options.production {
            let mut new_lock = Lockfile::new();
            new_lock.packages = lock_packages.clone();
            new_lock.save(&lock_path)?;
        }
    }

    if !options.quiet {
        for (requester, peer_name, peer_range) in peer_checks {
            let ok = lock_packages
                .get(&format!("node_modules/{peer_name}"))
                .is_some_and(|p| semver::matches(&peer_range, &p.version));
            if !ok {
                ui::warn(&format!(
                    "{requester} requires peer {peer_name}@{peer_range}, which is not installed"
                ));
            }
        }
    }

    materialize_packages(&agent, root_dir, &lock_packages, options)?;
    Ok(resolved_roots)
}
