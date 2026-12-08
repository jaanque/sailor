// Package inspection commands: `sailor outdated`, `sailor info`, and `sailor why`.

use crate::build_options;
use crate::lockfile::{LOCKFILE_NAME, Lockfile};
use crate::package::PackageJson;
use crate::parse_flags;
use crate::registry;
use crate::ui;
use std::collections::BTreeMap;
use std::path::Path;

pub fn cmd_outdated(cwd: &Path, args: &[String]) -> Result<(), String> {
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

pub fn cmd_info(cwd: &Path, args: &[String]) -> Result<(), String> {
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

pub fn cmd_why(cwd: &Path, args: &[String]) -> Result<(), String> {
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
