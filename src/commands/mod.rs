// Subcommand handlers for `sailor` (`init`, `install`/`add`, `update`, `remove`) and shared CLI helpers.

pub mod info;
pub mod list;
pub mod scripts;

use crate::CliFlags;
use crate::build_options;
use crate::package::PackageJson;
use crate::parse_flags;
use crate::registry::{self, RootSpec};
use crate::ui;
use std::fs;
use std::path::Path;
use std::time::Instant;

fn dir_name_or_app(cwd: &Path) -> &str {
    cwd.file_name().and_then(|n| n.to_str()).unwrap_or("app")
}

fn collect_roots_from_pkg(pkg: &PackageJson, production: bool) -> Vec<RootSpec> {
    let mut roots = Vec::new();
    for (alias, spec) in &pkg.dependencies {
        let (pkg_name, range) = registry::parse_dep_spec(alias, spec);
        roots.push(RootSpec {
            alias: alias.clone(),
            pkg_name,
            range,
            is_dev: false,
            is_optional: false,
        });
    }
    if !production {
        for (alias, spec) in &pkg.dev_dependencies {
            let (pkg_name, range) = registry::parse_dep_spec(alias, spec);
            roots.push(RootSpec {
                alias: alias.clone(),
                pkg_name,
                range,
                is_dev: true,
                is_optional: false,
            });
        }
    }
    for (alias, spec) in &pkg.optional_dependencies {
        let (pkg_name, range) = registry::parse_dep_spec(alias, spec);
        roots.push(RootSpec {
            alias: alias.clone(),
            pkg_name,
            range,
            is_dev: false,
            is_optional: true,
        });
    }
    roots
}

fn ensure_gitignore(cwd: &Path) -> Result<Option<&'static str>, String> {
    let gitignore_path = cwd.join(".gitignore");
    if !gitignore_path.exists() {
        fs::write(&gitignore_path, "node_modules/\n")
            .map_err(|e| format!("failed to write {}: {e}", gitignore_path.display()))?;
        return Ok(Some("created"));
    }
    let existing = fs::read_to_string(&gitignore_path)
        .map_err(|e| format!("failed to read {}: {e}", gitignore_path.display()))?;
    let already_ignored = existing.lines().any(|l| {
        matches!(
            l.trim(),
            "node_modules" | "node_modules/" | "/node_modules" | "/node_modules/"
        )
    });
    if already_ignored {
        return Ok(None);
    }
    let sep = if existing.is_empty() || existing.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    fs::write(&gitignore_path, format!("{existing}{sep}node_modules/\n"))
        .map_err(|e| format!("failed to write {}: {e}", gitignore_path.display()))?;
    Ok(Some("updated"))
}

pub fn cmd_init(cwd: &Path) -> Result<(), String> {
    let pkg_path = cwd.join("package.json");
    if pkg_path.exists() {
        return Err("package.json already exists".into());
    }
    PackageJson::default_for_dir(dir_name_or_app(cwd)).save(&pkg_path)?;
    println!(
        "{} Dropped anchor: created {}",
        ui::bold_cyan("⚓"),
        ui::cyan(&pkg_path.display().to_string())
    );
    if let Some(action) = ensure_gitignore(cwd)? {
        println!(
            "  {} {} {}",
            ui::green("+"),
            cwd.join(".gitignore").display(),
            ui::dim(&format!("({action}, ignores node_modules/)"))
        );
    }
    Ok(())
}

pub fn cmd_install(cwd: &Path, args: &[String]) -> Result<(), String> {
    let started = Instant::now();
    let flags: CliFlags = parse_flags(args)?;
    let options = build_options(cwd, &flags);
    let pkg_path = cwd.join("package.json");

    let mut pkg = if pkg_path.exists() {
        PackageJson::load(&pkg_path)?
    } else if !flags.positionals.is_empty() {
        PackageJson::default_for_dir(dir_name_or_app(cwd))
    } else {
        return Err("no package.json found (run `sailor init` first)".into());
    };

    if flags.positionals.is_empty() {
        let roots = collect_roots_from_pkg(&pkg, flags.production);
        if roots.is_empty() {
            if !flags.quiet {
                println!(
                    "{} {}",
                    ui::cyan("⛵"),
                    ui::dim("Calm seas — no dependencies to install.")
                );
            }
            return Ok(());
        }
        let resolved = registry::resolve_and_install(cwd, &roots, false, &options)?;
        if !flags.quiet {
            println!(
                "{} Docked {} root package(s) in {}",
                ui::bold_cyan("⚓"),
                ui::bold(&resolved.len().to_string()),
                ui::cyan(&format!("{:.2}s", started.elapsed().as_secs_f64()))
            );
        }
        return Ok(());
    }

    if flags.frozen_lockfile {
        return Err("cannot add new packages with --frozen-lockfile".into());
    }

    let mut new_specs: Vec<(String, Option<String>)> = Vec::new();
    for raw in &flags.positionals {
        let (name, range) = registry::parse_spec(raw);
        let range_str = range.unwrap_or("latest").to_string();
        if flags.save_dev {
            pkg.dev_dependencies
                .insert(name.to_string(), range_str.clone());
        } else if flags.save_optional {
            pkg.optional_dependencies
                .insert(name.to_string(), range_str.clone());
        } else {
            pkg.dependencies.insert(name.to_string(), range_str.clone());
        }
        new_specs.push((name.to_string(), range.map(str::to_string)));
    }

    let roots = collect_roots_from_pkg(&pkg, flags.production);
    let resolved = registry::resolve_and_install(cwd, &roots, true, &options)?;

    for (name, requested_range) in new_specs {
        if let Some((_, ver)) = resolved.iter().find(|(n, _)| n == &name) {
            let saved = match requested_range.as_deref() {
                Some(r) if r != "latest" => r.to_string(),
                _ => format!("^{ver}"),
            };
            if flags.save_dev {
                pkg.dev_dependencies.insert(name, saved);
            } else if flags.save_optional {
                pkg.optional_dependencies.insert(name, saved);
            } else {
                pkg.dependencies.insert(name, saved);
            }
        }
    }
    pkg.save(&pkg_path)?;

    if !flags.quiet {
        println!(
            "{} Smooth sailing — {} package(s) ready in {}",
            ui::bold_cyan("⛵"),
            ui::bold(&resolved.len().to_string()),
            ui::cyan(&format!("{:.2}s", started.elapsed().as_secs_f64()))
        );
    }
    Ok(())
}

pub fn cmd_update(cwd: &Path, args: &[String]) -> Result<(), String> {
    let started = Instant::now();
    let flags = parse_flags(args)?;
    let options = build_options(cwd, &flags);
    let pkg_path = cwd.join("package.json");
    let pkg = PackageJson::load(&pkg_path)?;
    let roots = collect_roots_from_pkg(&pkg, flags.production);

    if !flags.positionals.is_empty() {
        for t in &flags.positionals {
            if !roots.iter().any(|r| r.alias == *t) {
                return Err(format!("package '{t}' is not in package.json"));
            }
        }
    }

    if roots.is_empty() {
        println!("{} {}", ui::cyan("⛵"), ui::dim("No dependencies to update."));
        return Ok(());
    }

    let resolved = registry::resolve_and_install(cwd, &roots, true, &options)?;
    if !flags.quiet {
        println!(
            "{} Charted & updated {} root package(s) in {}",
            ui::bold_cyan("⚓"),
            ui::bold(&resolved.len().to_string()),
            ui::cyan(&format!("{:.2}s", started.elapsed().as_secs_f64()))
        );
    }
    Ok(())
}

pub fn cmd_remove(cwd: &Path, args: &[String]) -> Result<(), String> {
    let flags = parse_flags(args)?;
    if flags.positionals.is_empty() {
        return Err("usage: sailor remove <pkg...>".into());
    }
    let pkg_path = cwd.join("package.json");
    let mut pkg = PackageJson::load(&pkg_path)?;

    for name in &flags.positionals {
        if !registry::is_valid_pkg_name(name) {
            return Err(format!("invalid package name '{name}'"));
        }
        pkg.dependencies.remove(name);
        pkg.dev_dependencies.remove(name);
        pkg.optional_dependencies.remove(name);
        registry::remove_path_if_exists(&cwd.join("node_modules").join(name))?;
        println!("  {} {}", ui::red("✕"), name);
    }
    pkg.save(&pkg_path)?;

    let pruned = registry::prune_orphans(cwd, &pkg)?;
    if !flags.quiet && !pruned.is_empty() {
        println!(
            "{} Cast off {} orphan package(s).",
            ui::bold_cyan("⚓"),
            ui::bold(&pruned.len().to_string())
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn test_cmd_init_creates_package_json_and_gitignore() {
        let base = env::temp_dir().join(format!("sailor-init-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        cmd_init(&base).unwrap();
        assert!(base.join("package.json").exists());
        assert_eq!(
            fs::read_to_string(base.join(".gitignore")).unwrap(),
            "node_modules/\n"
        );

        let base2 = base.join("existing");
        fs::create_dir_all(&base2).unwrap();
        fs::write(base2.join(".gitignore"), "*.log").unwrap();
        cmd_init(&base2).unwrap();
        assert_eq!(
            fs::read_to_string(base2.join(".gitignore")).unwrap(),
            "*.log\nnode_modules/\n"
        );

        let _ = fs::remove_dir_all(&base);
    }
}
