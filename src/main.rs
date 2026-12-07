// CLI entry point for sailor: parses subcommands and dispatches package, script, and list actions.
// Delegates registry resolution and secure tarball installation to the `registry` module.

mod package;
mod registry;
mod semver;

use package::PackageJson;
use std::env;
use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode};

fn print_help() {
    println!(
        "sailor - ultra-minimal npm in Rust

USAGE:
  sailor init                   Create a minimal package.json
  sailor add <pkg[@ver]...>     Add and install packages into node_modules
  sailor install [pkg[@ver]...] Install dependencies (or add new packages)
  sailor run <script>           Run a script from package.json
  sailor list                   List installed packages in node_modules
  sailor remove <pkg...>        Remove packages from package.json and node_modules"
    );
}

fn dir_name_or_app(cwd: &Path) -> &str {
    cwd.file_name().and_then(|n| n.to_str()).unwrap_or("app")
}

fn cmd_init(cwd: &Path) -> Result<(), String> {
    let pkg_path = cwd.join("package.json");
    if pkg_path.exists() {
        return Err("package.json already exists".into());
    }
    PackageJson::default_for_dir(dir_name_or_app(cwd)).save(&pkg_path)?;
    println!("Created {}", pkg_path.display());
    Ok(())
}

fn cmd_install(cwd: &Path, specs: &[String]) -> Result<(), String> {
    let pkg_path = cwd.join("package.json");
    let mut pkg = if pkg_path.exists() {
        PackageJson::load(&pkg_path)?
    } else if !specs.is_empty() {
        PackageJson::default_for_dir(dir_name_or_app(cwd))
    } else {
        return Err("no package.json found (run `sailor init` first)".into());
    };

    if specs.is_empty() {
        let roots: Vec<(String, String)> = pkg
            .dependencies
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if roots.is_empty() {
            println!("No dependencies to install.");
            return Ok(());
        }
        registry::install_packages(cwd, &roots)?;
        return Ok(());
    }

    let roots: Vec<(String, String)> = specs
        .iter()
        .map(|s| {
            let (name, range) = registry::parse_spec(s);
            (name.to_string(), range.unwrap_or("latest").to_string())
        })
        .collect();

    for (name, ver) in registry::install_packages(cwd, &roots)? {
        let range = specs
            .iter()
            .find(|s| registry::parse_spec(s).0 == name)
            .and_then(|s| registry::parse_spec(s).1);
        let saved = match range {
            Some(r) if r != "latest" => r.to_string(),
            _ => format!("^{ver}"),
        };
        pkg.dependencies.insert(name, saved);
    }
    pkg.save(&pkg_path)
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

fn cmd_run(cwd: &Path, args: &[String]) -> Result<(), String> {
    let script_name = args.first().ok_or("usage: sailor run <script>")?;
    let pkg = PackageJson::load(&cwd.join("package.json"))?;
    let cmd_str = pkg
        .scripts
        .get(script_name)
        .ok_or_else(|| format!("script '{script_name}' not found in package.json"))?;

    let extra = if args.len() > 1 {
        let escaped: Vec<String> = args[1..].iter().map(|a| shell_escape(a)).collect();
        format!(" {}", escaped.join(" "))
    } else {
        String::new()
    };
    let full_cmd = format!("{cmd_str}{extra}");
    println!("> {full_cmd}");

    let current_path = env::var_os("PATH").unwrap_or_default();
    let paths = std::iter::once(cwd.join("node_modules/.bin")).chain(env::split_paths(&current_path));
    let new_path = env::join_paths(paths).map_err(|e| format!("PATH error: {e}"))?;

    let (shell, flag) = if cfg!(windows) { ("cmd", "/C") } else { ("sh", "-c") };
    let status = Command::new(shell)
        .args([flag, &full_cmd])
        .env("PATH", new_path)
        .status()
        .map_err(|e| format!("failed to run script: {e}"))?;

    if !status.success() {
        return Err(format!("script '{script_name}' exited with {status}"));
    }
    Ok(())
}

fn print_pkg_entry(dir: &Path, name: &str) {
    let ver = PackageJson::load(&dir.join("package.json"))
        .ok()
        .and_then(|p| p.version)
        .unwrap_or_else(|| "?".into());
    println!("{name}@{ver}");
}

fn cmd_list(cwd: &Path) -> Result<(), String> {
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
                    print_pkg_entry(&sub.path(), &format!("{name_str}/{}", sub.file_name().to_string_lossy()));
                }
            }
        } else {
            print_pkg_entry(&path, &name_str);
        }
    }
    Ok(())
}

fn cmd_remove(cwd: &Path, names: &[String]) -> Result<(), String> {
    if names.is_empty() {
        return Err("usage: sailor remove <pkg...>".into());
    }
    let pkg_path = cwd.join("package.json");
    let mut pkg = PackageJson::load(&pkg_path)?;

    for name in names {
        if !registry::is_valid_pkg_name(name) {
            return Err(format!("invalid package name '{name}'"));
        }
        pkg.dependencies.remove(name);
        registry::remove_path_if_exists(&cwd.join("node_modules").join(name))?;
        println!("- {name}");
    }
    pkg.save(&pkg_path)
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let cwd = env::current_dir().map_err(|e| format!("cwd error: {e}"))?;

    match args.first().map(String::as_str) {
        None | Some("help" | "--help" | "-h") => {
            print_help();
            Ok(())
        }
        Some("init") => cmd_init(&cwd),
        Some("install" | "i" | "add") => cmd_install(&cwd, &args[1..]),
        Some("run") => cmd_run(&cwd, &args[1..]),
        Some("list" | "ls") => cmd_list(&cwd),
        Some("remove" | "rm" | "uninstall") => cmd_remove(&cwd, &args[1..]),
        Some(other) => Err(format!("unknown command '{other}' (try `sailor help`)")),
    }
}

fn main() -> ExitCode {
    if let Err(err) = run() {
        eprintln!("error: {err}");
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
}
