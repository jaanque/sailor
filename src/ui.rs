// Terminal styling and nautical ("sailor") branding helpers.
// Automatically disables ANSI escape codes when output is piped or `NO_COLOR` is set.

use std::env;
use std::io::IsTerminal;
use std::sync::OnceLock;

static COLOR_STDOUT: OnceLock<bool> = OnceLock::new();
static COLOR_STDERR: OnceLock<bool> = OnceLock::new();

fn env_allows_color() -> bool {
    env::var_os("NO_COLOR").is_none()
        && env::var("TERM").map(|t| t != "dumb").unwrap_or(true)
}

pub fn use_color_stdout() -> bool {
    *COLOR_STDOUT.get_or_init(|| env_allows_color() && std::io::stdout().is_terminal())
}

pub fn use_color_stderr() -> bool {
    *COLOR_STDERR.get_or_init(|| env_allows_color() && std::io::stderr().is_terminal())
}

fn paint(enabled: bool, code: &str, text: &str) -> String {
    if enabled {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub fn bold(text: &str) -> String {
    paint(use_color_stdout(), "1", text)
}

pub fn dim(text: &str) -> String {
    paint(use_color_stdout(), "2", text)
}

pub fn cyan(text: &str) -> String {
    paint(use_color_stdout(), "36", text)
}

pub fn bold_cyan(text: &str) -> String {
    paint(use_color_stdout(), "1;36", text)
}

pub fn green(text: &str) -> String {
    paint(use_color_stdout(), "32", text)
}

pub fn yellow(text: &str) -> String {
    paint(use_color_stdout(), "33", text)
}

pub fn red(text: &str) -> String {
    paint(use_color_stdout(), "31", text)
}

pub fn warn(msg: &str) {
    let prefix = paint(use_color_stderr(), "1;33", "⚠ warning:");
    eprintln!("{prefix} {msg}");
}

pub fn error(msg: &str) {
    let prefix = paint(use_color_stderr(), "1;31", "✕ error:");
    eprintln!("{prefix} {msg}");
}
