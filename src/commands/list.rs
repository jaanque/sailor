// Dependency tree listing command (`sailor list` / `sailor ls`).

use crate::lockfile::{LOCKFILE_NAME, Lockfile};
use crate::package::PackageJson;
use crate::parse_flags;
use crate::ui;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

fn print_tree_node(
    lock: &Lockfile,
    rel_path: &str,
    alias: &str,
    prefix: &str,
    is_last: bool,
    depth: usize,
    max_depth: usize,
    visited: &mut HashSet<String>,
) {
    let connector = if is_last { "└── " } else { "├── " };
    let Some(locked) = lock.packages.get(rel_path) else {
        println!(
            "{}{}{} {}",
            ui::dim(prefix),
            ui::dim(connector),
            alias,
            ui::red("(missing)")
        );
        return;
    };
    let tag = if locked.dev {
        ui::dim(" (dev)")
    } else if locked.optional {
        ui::yellow(" (optional)")
    } else {
        String::new()
    };
    println!(
        "{}{}{}{}{}",
        ui::dim(prefix),
        ui::dim(connector),
        ui::bold(alias),
        ui::cyan(&format!("@{}", locked.version)),
        tag
    );

    if depth >= max_depth || !visited.insert(rel_path.to_string()) {
        return;
    }

    let child_prefix = if is_last {
        format!("{prefix}    ")
    } else {
        format!("{prefix}│   ")
    };
    let deps: Vec<&String> = locked.dependencies.keys().collect();
    for (idx, dep_alias) in deps.iter().enumerate() {
        let last = idx + 1 == deps.len();
        let nested = format!("{rel_path}/node_modules/{dep_alias}");
        let top = format!("node_modules/{dep_alias}");
        let child_key = if lock.packages.contains_key(&nested) {
            nested
        } else {
            top
        };
        print_tree_node(
            lock,
            &child_key,
            dep_alias,
            &child_prefix,
            last,
            depth + 1,
            max_depth,
            visited,
        );
    }
}

pub fn cmd_list(cwd: &Path, args: &[String]) -> Result<(), String> {
    let flags = parse_flags(args)?;
    let lock_path = cwd.join(LOCKFILE_NAME);
    let pkg_path = cwd.join("package.json");

    if lock_path.exists() && pkg_path.exists() {
        let lock = Lockfile::load(&lock_path)?;
        let pkg = PackageJson::load(&pkg_path)?;

        if flags.json {
            let mut map = BTreeMap::new();
            for (k, v) in &lock.packages {
                map.insert(k.clone(), v.version.clone());
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?
            );
            return Ok(());
        }

        let root_name = pkg.name.as_deref().unwrap_or("app");
        let root_ver = pkg.version.as_deref().unwrap_or("0.0.0");
        println!(
            "{} {}{}",
            ui::bold_cyan("⚓"),
            ui::bold(root_name),
            ui::cyan(&format!("@{root_ver}"))
        );

        let roots: Vec<String> = pkg
            .dependencies
            .keys()
            .chain(pkg.dev_dependencies.keys())
            .chain(pkg.optional_dependencies.keys())
            .cloned()
            .collect();
        let max_depth = flags.depth.unwrap_or(usize::MAX);
        let mut visited = HashSet::new();
        for (idx, alias) in roots.iter().enumerate() {
            let last = idx + 1 == roots.len();
            print_tree_node(
                &lock,
                &format!("node_modules/{alias}"),
                alias,
                "",
                last,
                0,
                max_depth,
                &mut visited,
            );
        }
        return Ok(());
    }

    let nm = cwd.join("node_modules");
    if !nm.exists() {
        println!("(empty)");
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(&nm)
        .map_err(|e| format!("read node_modules: {e}"))?
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        if name_str.starts_with('.') || !path.is_dir() {
            continue;
        }
        if name_str.starts_with('@') {
            if let Ok(scoped) = fs::read_dir(&path) {
                for sub in scoped.filter_map(Result::ok) {
                    let ver = PackageJson::load(&sub.path().join("package.json"))
                        .ok()
                        .and_then(|p| p.version)
                        .unwrap_or_else(|| "?".into());
                    println!("{name_str}/{}@{ver}", sub.file_name().to_string_lossy());
                }
            }
        } else {
            let ver = PackageJson::load(&path.join("package.json"))
                .ok()
                .and_then(|p| p.version)
                .unwrap_or_else(|| "?".into());
            println!("{name_str}@{ver}");
        }
    }
    Ok(())
}
