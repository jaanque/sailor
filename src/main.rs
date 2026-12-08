// CLI entry point for sailor: parses subcommands, flags, and dispatches package actions.
// Supports lockfiles, dev/optional/peer deps, lifecycle hooks, cache, update, outdated, and exec.

mod cache;
mod config;
mod lockfile;
mod package;
mod registry;
mod semver;
mod ui;

use lockfile::{LOCKFILE_NAME, Lockfile};
use package::PackageJson;
use registry::{InstallOptions, RootSpec};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::Instant;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn print_help() {
    println!(
        "{} {} — {}

{}
  sailor init                       Create a minimal package.json
  sailor add <pkg[@ver]...>         Add and install packages into node_modules
  sailor install [pkg[@ver]...]     Install dependencies (alias: i)
  sailor update [pkg...]            Update packages to latest matching versions (alias: upgrade)
  sailor remove <pkg...>            Remove packages and prune orphans (aliases: rm, uninstall)
  sailor run <script> [args...]     Run a script (with pre/post hooks) from package.json
  sailor exec <cmd> [args...]       Execute a binary from node_modules/.bin (alias: x)
  sailor list                       Show dependency tree (alias: ls)
  sailor outdated                   Check for outdated direct dependencies
  sailor info <pkg[@ver]>           Show registry metadata for a package (alias: view)
  sailor why <pkg>                  Show why a package is installed (via sailor.lock)

{}
  -D, --save-dev                    Save added packages to devDependencies
  -O, --save-optional               Save added packages to optionalDependencies
      --production, --omit=dev      Skip devDependencies during install
      --frozen-lockfile             Fail if sailor.lock is missing or out of sync
      --offline                     Use local cache only, fail on cache miss
      --ignore-scripts              Skip preinstall/install/postinstall scripts
      --registry <url>              Override npm registry URL
      --depth <n>                   Max depth for `sailor list`
      --json                        JSON output for `list` and `outdated`
  -q, --quiet                       Suppress non-error output
  -v, --verbose                     Verbose warnings
  -V, --version                     Print sailor version",
        ui::bold_cyan("⚓ sailor"),
        ui::dim(&format!("v{VERSION}")),
        ui::dim("fast, central-store Node.js package manager in Rust"),
        ui::bold("USAGE:"),
        ui::bold("FLAGS:")
    );
}

#[derive(Debug, Default)]
struct CliFlags {
    save_dev: bool,
    save_optional: bool,
    production: bool,
    frozen_lockfile: bool,
    offline: bool,
    ignore_scripts: bool,
    quiet: bool,
    verbose: bool,
    json: bool,
    depth: Option<usize>,
    registry: Option<String>,
    positionals: Vec<String>,
}

fn parse_flags(args: &[String]) -> Result<CliFlags, String> {
    let mut flags = CliFlags::default();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            flags.positionals.extend_from_slice(&args[i + 1..]);
            break;
        }
        if a == "-D" || a == "--save-dev" {
            flags.save_dev = true;
        } else if a == "-O" || a == "--save-optional" {
            flags.save_optional = true;
        } else if a == "--production" || a == "--omit=dev" {
            flags.production = true;
        } else if a == "--frozen-lockfile" {
            flags.frozen_lockfile = true;
        } else if a == "--offline" {
            flags.offline = true;
        } else if a == "--ignore-scripts" {
            flags.ignore_scripts = true;
        } else if a == "-q" || a == "--quiet" {
            flags.quiet = true;
        } else if a == "-v" || a == "--verbose" {
            flags.verbose = true;
        } else if a == "--json" {
            flags.json = true;
        } else if let Some(val) = a.strip_prefix("--registry=") {
            flags.registry = Some(val.to_string());
        } else if a == "--registry" {
            i += 1;
            let val = args.get(i).ok_or("--registry requires a URL")?;
            flags.registry = Some(val.clone());
        } else if let Some(val) = a.strip_prefix("--depth=") {
            flags.depth = Some(val.parse().map_err(|_| format!("invalid --depth '{val}'"))?);
        } else if a == "--depth" {
            i += 1;
            let val = args.get(i).ok_or("--depth requires a number")?;
            flags.depth = Some(val.parse().map_err(|_| format!("invalid --depth '{val}'"))?);
        } else if a.starts_with('-') {
            return Err(format!("unknown flag '{a}'"));
        } else {
            flags.positionals.push(a.clone());
        }
        i += 1;
    }
    Ok(flags)
}

fn build_options(cwd: &Path, flags: &CliFlags) -> InstallOptions {
    let mut opts = InstallOptions::from_env(cwd, flags.registry.as_deref());
    opts.production = flags.production;
    opts.frozen_lockfile = flags.frozen_lockfile;
    opts.offline = flags.offline;
    opts.ignore_scripts = flags.ignore_scripts;
    opts.quiet = flags.quiet;
    opts.verbose = flags.verbose;
    opts
}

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
    let already_ignored = existing
        .lines()
        .any(|l| matches!(l.trim(), "node_modules" | "node_modules/" | "/node_modules" | "/node_modules/"));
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

fn cmd_init(cwd: &Path) -> Result<(), String> {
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

fn cmd_install(cwd: &Path, args: &[String]) -> Result<(), String> {
    let started = Instant::now();
    let flags = parse_flags(args)?;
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
            pkg.dev_dependencies.insert(name.to_string(), range_str.clone());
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

fn cmd_update(cwd: &Path, args: &[String]) -> Result<(), String> {
    let started = Instant::now();
    let flags = parse_flags(args)?;
    let options = build_options(cwd, &flags);
    let pkg_path = cwd.join("package.json");
    let pkg = PackageJson::load(&pkg_path)?;
    let mut roots = collect_roots_from_pkg(&pkg, flags.production);

    if !flags.positionals.is_empty() {
        let targets: std::collections::HashSet<&str> =
            flags.positionals.iter().map(String::as_str).collect();
        for r in &roots {
            if !targets.contains(r.alias.as_str()) {
                // Keep existing behavior: re-resolving all roots updates lockfile cleanly
            }
        }
        // Validate all requested names exist in package.json
        for t in &targets {
            if !roots.iter().any(|r| r.alias == *t) {
                return Err(format!("package '{t}' is not in package.json"));
            }
        }
        let _ = &mut roots;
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

#[cfg(unix)]
fn shell_escape(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            matches!(
                b,
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'/' | b'-' | b'=' | b'+' | b':'
            )
        })
    {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

#[cfg(windows)]
fn shell_escape(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .bytes()
            .any(|b| matches!(b, b' ' | b'\t' | b'"' | b'&' | b'|' | b'<' | b'>' | b'^' | b'%'))
    {
        return arg.to_string();
    }
    format!("\"{}\"", arg.replace('"', "\"\""))
}

fn run_shell_command(cwd: &Path, full_cmd: &str) -> Result<(), String> {
    println!("{} {}", ui::bold_cyan("⛵ >"), ui::dim(full_cmd));
    let current_path = env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(cwd.join("node_modules/.bin")).chain(env::split_paths(&current_path));
    let new_path = env::join_paths(paths).map_err(|e| format!("PATH error: {e}"))?;

    let (shell, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    let status = Command::new(shell)
        .args([flag, full_cmd])
        .current_dir(cwd)
        .env("PATH", new_path)
        .env("NODE_PRESERVE_SYMLINKS", "1")
        .status()
        .map_err(|e| format!("failed to run script: {e}"))?;

    if !status.success() {
        return Err(format!("command exited with {status}"));
    }
    Ok(())
}

fn cmd_run(cwd: &Path, args: &[String]) -> Result<(), String> {
    let script_name = args.first().ok_or("usage: sailor run <script> [args...]")?;
    let pkg = PackageJson::load(&cwd.join("package.json"))?;
    let cmd_str = pkg
        .scripts
        .get(script_name)
        .ok_or_else(|| format!("script '{script_name}' not found in package.json"))?;

    let pre_name = format!("pre{script_name}");
    if let Some(pre_cmd) = pkg.scripts.get(&pre_name) {
        run_shell_command(cwd, pre_cmd)?;
    }

    let extra = if args.len() > 1 {
        let escaped: Vec<String> = args[1..].iter().map(|a| shell_escape(a)).collect();
        format!(" {}", escaped.join(" "))
    } else {
        String::new()
    };
    run_shell_command(cwd, &format!("{cmd_str}{extra}"))?;

    let post_name = format!("post{script_name}");
    if let Some(post_cmd) = pkg.scripts.get(&post_name) {
        run_shell_command(cwd, post_cmd)?;
    }
    Ok(())
}

fn cmd_exec(cwd: &Path, args: &[String]) -> Result<(), String> {
    let cmd = args.first().ok_or("usage: sailor exec <cmd> [args...]")?;
    let current_path = env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(cwd.join("node_modules/.bin")).chain(env::split_paths(&current_path));
    let new_path = env::join_paths(paths).map_err(|e| format!("PATH error: {e}"))?;

    let status = Command::new(cmd)
        .args(&args[1..])
        .current_dir(cwd)
        .env("PATH", new_path)
        .env("NODE_PRESERVE_SYMLINKS", "1")
        .status()
        .map_err(|e| format!("failed to execute '{cmd}': {e}"))?;

    if !status.success() {
        return Err(format!("'{cmd}' exited with {status}"));
    }
    Ok(())
}

fn print_tree_node(
    lock: &Lockfile,
    rel_path: &str,
    alias: &str,
    prefix: &str,
    is_last: bool,
    depth: usize,
    max_depth: usize,
    visited: &mut std::collections::HashSet<String>,
) {
    let connector = if prefix.is_empty() && is_last {
        "└── "
    } else if is_last {
        "└── "
    } else {
        "├── "
    };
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

fn cmd_list(cwd: &Path, args: &[String]) -> Result<(), String> {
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
        let mut visited = std::collections::HashSet::new();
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

fn cmd_remove(cwd: &Path, args: &[String]) -> Result<(), String> {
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

fn cmd_outdated(cwd: &Path, args: &[String]) -> Result<(), String> {
    let flags = parse_flags(args)?;
    let options = build_options(cwd, &flags);
    let pkg = PackageJson::load(&cwd.join("package.json"))?;
    let entries = registry::check_outdated(cwd, &pkg, &options)?;

    if flags.json {
        let mut map = BTreeMap::new();
        for e in &entries {
            map.insert(
                e.name.clone(),
                serde_json::json!({
                    "current": e.current,
                    "wanted": e.wanted,
                    "latest": e.latest,
                    "type": e.dep_type,
                }),
            );
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?
        );
        return Ok(());
    }

    if entries.is_empty() {
        println!(
            "{} {}",
            ui::bold_cyan("⛵"),
            ui::green("Shipshape! All dependencies are up to date.")
        );
        return Ok(());
    }

    println!(
        "{}",
        ui::bold(&format!(
            "{:<24} {:<12} {:<12} {:<12} {}",
            "Package", "Current", "Wanted", "Latest", "Location"
        ))
    );
    for e in entries {
        println!(
            "{:<24} {:<12} {:<12} {:<12} {}",
            ui::bold(&e.name),
            ui::red(&e.current),
            ui::yellow(&e.wanted),
            ui::cyan(&e.latest),
            ui::dim(e.dep_type)
        );
    }
    Ok(())
}

fn cmd_info(cwd: &Path, args: &[String]) -> Result<(), String> {
    let flags = parse_flags(args)?;
    let spec = flags
        .positionals
        .first()
        .ok_or("usage: sailor info <pkg[@ver]>")?;
    let options = build_options(cwd, &flags);
    let (name, range) = registry::parse_spec(spec);
    let agent = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(30))
        .build();
    let manifest = registry::fetch_manifest_uncached(&agent, name, &options)?;
    let info = registry::resolve_version(&manifest, range)?;

    println!(
        "{} {}{}",
        ui::bold_cyan("⚓"),
        ui::bold(name),
        ui::cyan(&format!("@{}", info.version))
    );
    if let Some(desc) = &manifest.description {
        println!("  {}", ui::dim(desc));
    }
    if let Some(home) = &manifest.homepage {
        println!("  {} {}", ui::dim("homepage:"), home);
    }
    if let Some(lic) = &manifest.license {
        println!("  {} {}", ui::dim("license: "), lic);
    }
    if !info.dependencies.is_empty() {
        println!("  {} {}", ui::dim("deps:    "), info.dependencies.len());
        for (k, v) in &info.dependencies {
            println!("    {} {}", k, ui::cyan(v));
        }
    }
    println!("  {} {}", ui::dim("tarball: "), ui::dim(&info.dist.tarball));
    Ok(())
}

fn cmd_why(cwd: &Path, args: &[String]) -> Result<(), String> {
    let flags = parse_flags(args)?;
    let target = flags.positionals.first().ok_or("usage: sailor why <pkg>")?;
    let pkg = PackageJson::load(&cwd.join("package.json"))?;
    let lock = Lockfile::load(&cwd.join(LOCKFILE_NAME))?;

    let mut reasons = Vec::new();
    if let Some(r) = pkg.dependencies.get(target) {
        reasons.push(format!("package.json (dependencies: {r})"));
    }
    if let Some(r) = pkg.dev_dependencies.get(target) {
        reasons.push(format!("package.json (devDependencies: {r})"));
    }
    if let Some(r) = pkg.optional_dependencies.get(target) {
        reasons.push(format!("package.json (optionalDependencies: {r})"));
    }

    for (path, locked) in &lock.packages {
        if let Some(r) = locked.dependencies.get(target) {
            reasons.push(format!("{path}@{} -> {target}@{r}", locked.version));
        }
        if let Some(r) = locked.optional_dependencies.get(target) {
            reasons.push(format!(
                "{path}@{} -> {target}@{r} (optional)",
                locked.version
            ));
        }
    }

    if reasons.is_empty() {
        println!("'{target}' is not referenced in package.json or sailor.lock.");
    } else {
        for r in reasons {
            println!("  {r}");
        }
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let cwd = env::current_dir().map_err(|e| format!("cwd error: {e}"))?;

    match args.first().map(String::as_str) {
        None | Some("help" | "--help" | "-h") => {
            print_help();
            Ok(())
        }
        Some("--version" | "-V") => {
            println!("{} {}", ui::bold_cyan("⚓ sailor"), ui::dim(&format!("v{VERSION}")));
            Ok(())
        }
        Some("init") => cmd_init(&cwd),
        Some("install" | "i" | "add") => cmd_install(&cwd, &args[1..]),
        Some("update" | "upgrade") => cmd_update(&cwd, &args[1..]),
        Some("remove" | "rm" | "uninstall") => cmd_remove(&cwd, &args[1..]),
        Some("run") => cmd_run(&cwd, &args[1..]),
        Some("exec" | "x") => cmd_exec(&cwd, &args[1..]),
        Some("list" | "ls") => cmd_list(&cwd, &args[1..]),
        Some("outdated") => cmd_outdated(&cwd, &args[1..]),
        Some("info" | "view") => cmd_info(&cwd, &args[1..]),
        Some("why") => cmd_why(&cwd, &args[1..]),
        Some(other) => Err(format!("unknown command '{other}' (try `sailor help`)")),
    }
}

fn main() -> ExitCode {
    if let Err(err) = run() {
        ui::error(&err);
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_shell_escape() {
        assert_eq!(shell_escape("--watch"), "--watch");
        #[cfg(unix)]
        {
            assert_eq!(shell_escape("foo; rm -rf /"), "'foo; rm -rf /'");
            assert_eq!(shell_escape("it's"), "'it'\\''s'");
        }
    }

    #[test]
    fn test_parse_flags() {
        let args: Vec<String> = vec![
            "-D",
            "--frozen-lockfile",
            "--registry",
            "https://npm.test",
            "lodash",
            "chalk@^5.0.0",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let f = parse_flags(&args).unwrap();
        assert!(f.save_dev);
        assert!(f.frozen_lockfile);
        assert_eq!(f.registry.as_deref(), Some("https://npm.test"));
        assert_eq!(f.positionals, vec!["lodash", "chalk@^5.0.0"]);
    }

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

        // Existing .gitignore should preserve existing rules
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
