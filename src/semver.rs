/// Minimal semver representation (major.minor.patch).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// Parses a stable semver string like `1.2.3` or `v1.2.3`.
    /// Pre-release versions (containing `-`) return `None` unless `allow_prerelease` is true.
    pub fn parse(s: &str, allow_prerelease: bool) -> Option<Self> {
        let s = s.trim().strip_prefix('v').unwrap_or(s.trim());
        let core = if let Some((c, _)) = s.split_once('-') {
            if !allow_prerelease {
                return None;
            }
            c
        } else {
            s
        };
        let core = core.split_once('+').map_or(core, |(c, _)| c);
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().unwrap_or("0").parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

fn matches_single(cond: &str, v: Version) -> bool {
    let cond = cond.trim();
    if cond.is_empty() || cond == "*" || cond == "x" || cond == "latest" {
        return true;
    }

    if let Some(rest) = cond.strip_prefix('^') {
        let Some(min) = Version::parse(rest, true) else {
            return false;
        };
        let upper = if min.major > 0 {
            Version {
                major: min.major + 1,
                minor: 0,
                patch: 0,
            }
        } else if min.minor > 0 {
            Version {
                major: 0,
                minor: min.minor + 1,
                patch: 0,
            }
        } else {
            Version {
                major: 0,
                minor: 0,
                patch: min.patch + 1,
            }
        };
        return v >= min && v < upper;
    }

    if let Some(rest) = cond.strip_prefix('~') {
        let Some(min) = Version::parse(rest, true) else {
            return false;
        };
        let upper = Version {
            major: min.major,
            minor: min.minor + 1,
            patch: 0,
        };
        return v >= min && v < upper;
    }

    if let Some(rest) = cond.strip_prefix(">=") {
        return Version::parse(rest, true).is_some_and(|t| v >= t);
    }
    if let Some(rest) = cond.strip_prefix("<=") {
        return Version::parse(rest, true).is_some_and(|t| v <= t);
    }
    if let Some(rest) = cond.strip_prefix('>') {
        return Version::parse(rest, true).is_some_and(|t| v > t);
    }
    if let Some(rest) = cond.strip_prefix('<') {
        return Version::parse(rest, true).is_some_and(|t| v < t);
    }
    if let Some(rest) = cond.strip_prefix('=') {
        return Version::parse(rest, true).is_some_and(|t| v == t);
    }

    // Handle wildcard ranges like `1.x`, `1.*`, `1.2.x`, `1.2.*`
    let clean = cond.strip_prefix('v').unwrap_or(cond);
    let parts: Vec<&str> = clean.split('.').collect();
    let is_wild = |s: &str| matches!(s, "x" | "X" | "*");
    if parts.len() == 2
        && is_wild(parts[1])
        && let Ok(major) = parts[0].parse::<u64>()
    {
        return v.major == major;
    }
    if parts.len() == 3
        && is_wild(parts[2])
        && let (Ok(major), Ok(minor)) = (parts[0].parse::<u64>(), parts[1].parse::<u64>())
    {
        return v.major == major && v.minor == minor;
    }

    Version::parse(cond, true).is_some_and(|t| v == t)
}

fn split_comparators(branch: &str) -> Vec<String> {
    let tokens: Vec<&str> = branch.split_whitespace().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let t = tokens[i];
        if matches!(t, ">=" | "<=" | ">" | "<" | "=" | "^" | "~") && i + 1 < tokens.len() {
            out.push(format!("{t}{}", tokens[i + 1]));
            i += 2;
        } else {
            out.push(t.to_string());
            i += 1;
        }
    }
    out
}

/// Checks whether `version_str` satisfies an npm semver `range` (supports `||`, space-separated AND, `^`, `~`, comparisons, `*`).
pub fn matches(range: &str, version_str: &str) -> bool {
    let range = range.trim();
    if range == version_str.trim() {
        return true;
    }
    let Some(v) = Version::parse(version_str, false) else {
        return false;
    };
    range.split("||").any(|branch| {
        let parts = split_comparators(branch);
        !parts.is_empty() && parts.iter().all(|p| matches_single(p, v))
    })
}

/// Picks the highest version string from `versions` that satisfies `range`.
pub fn resolve_best<'a>(versions: impl Iterator<Item = &'a str>, range: &str) -> Option<&'a str> {
    versions
        .filter(|&ver| matches(range, ver))
        .filter_map(|ver| Version::parse(ver, true).map(|parsed| (parsed, ver)))
        .max_by_key(|(parsed, _)| *parsed)
        .map(|(_, ver)| ver)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_caret_and_tilde() {
        assert!(matches("^1.2.3", "1.9.0"));
        assert!(!matches("^1.2.3", "2.0.0"));
        assert!(matches("^0.2.3", "0.2.9"));
        assert!(!matches("^0.2.3", "0.3.0"));
        assert!(matches("~1.2.3", "1.2.9"));
        assert!(!matches("~1.2.3", "1.3.0"));
    }

    #[test]
    fn test_or_and_comparisons() {
        assert!(matches("^1.0.0 || ^2.0.0", "2.4.1"));
        assert!(matches(">=1.2.0 <2.0.0", "1.5.0"));
        assert!(matches(">= 2.1.2 < 3.0.0", "2.1.3"));
        assert!(matches("1.x", "1.9.0"));
        assert!(!matches(">=1.2.0 <2.0.0", "2.0.0"));
    }

    #[test]
    fn test_resolve_best() {
        let vers = ["1.0.0", "1.4.2", "1.5.0-alpha.1", "2.0.0"];
        assert_eq!(resolve_best(vers.into_iter(), "^1.0.0"), Some("1.4.2"));
    }
}
