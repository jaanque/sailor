// Script and binary execution commands (`sailor run`, `sailor exec`).

use crate::package::PackageJson;
use crate::ui;
use std::env;
use std::path::Path;
use std::process::Command;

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

pub fn cmd_run(cwd: &Path, args: &[String]) -> Result<(), String> {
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

pub fn cmd_exec(cwd: &Path, args: &[String]) -> Result<(), String> {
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
