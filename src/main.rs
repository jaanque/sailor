// CLI entry point for sailor: parses global flags and dispatches subcommands.

mod cache;
mod commands;
mod config;
mod lockfile;
mod package;
mod registry;
mod semver;
mod ui;

use registry::InstallOptions;
use std::env;
use std::path::Path;
use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn print_help() {
    println!(
        "{} {} — {}

{}
  sailor init                       Create package.json and .gitignore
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
pub(crate) struct CliFlags {
    pub save_dev: bool,
    pub save_optional: bool,
    pub production: bool,
    pub frozen_lockfile: bool,
    pub offline: bool,
    pub ignore_scripts: bool,
    pub quiet: bool,
    pub verbose: bool,
    pub json: bool,
    pub depth: Option<usize>,
    pub registry: Option<String>,
    pub positionals: Vec<String>,
}

pub(crate) fn parse_flags(args: &[String]) -> Result<CliFlags, String> {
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

pub(crate) fn build_options(cwd: &Path, flags: &CliFlags) -> InstallOptions {
    let mut opts = InstallOptions::from_env(cwd, flags.registry.as_deref());
    opts.production = flags.production;
    opts.frozen_lockfile = flags.frozen_lockfile;
    opts.offline = flags.offline;
    opts.ignore_scripts = flags.ignore_scripts;
    opts.quiet = flags.quiet;
    opts.verbose = flags.verbose;
    opts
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
        Some("init") => commands::cmd_init(&cwd),
        Some("install" | "i" | "add") => commands::cmd_install(&cwd, &args[1..]),
        Some("update" | "upgrade") => commands::cmd_update(&cwd, &args[1..]),
        Some("remove" | "rm" | "uninstall") => commands::cmd_remove(&cwd, &args[1..]),
        Some("run") => commands::scripts::cmd_run(&cwd, &args[1..]),
        Some("exec" | "x") => commands::scripts::cmd_exec(&cwd, &args[1..]),
        Some("list" | "ls") => commands::list::cmd_list(&cwd, &args[1..]),
        Some("outdated") => commands::info::cmd_outdated(&cwd, &args[1..]),
        Some("info" | "view") => commands::info::cmd_info(&cwd, &args[1..]),
        Some("why") => commands::info::cmd_why(&cwd, &args[1..]),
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
}
