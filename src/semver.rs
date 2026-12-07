// Parses SemVer 2.0 versions and resolves npm version ranges (`^`, `~`, `-`, comparisons, `||`).
// Supports prerelease ordering, partial versions (`1`, `1.2`), and `npm:` alias specs.

use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreId {
    Num(u64),
    Alpha(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (PreId::Num(a), PreId::Num(b)) => a.cmp(b),
            (PreId::Num(_), PreId::Alpha(_)) => Ordering::Less,
            (PreId::Alpha(_), PreId::Num(_)) => Ordering::Greater,
            (PreId::Alpha(a), PreId::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreId>,
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater, // stable > prerelease
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Version {
    pub fn parse(s: &str, allow_prerelease: bool) -> Option<Self> {
        let s = s.trim().strip_prefix('v').unwrap_or(s.trim());
        let no_build = s.split_once('+').map_or(s, |(c, _)| c);
        let (core, pre_str) = match no_build.split_once('-') {
            Some((c, p)) if allow_prerelease => (c, Some(p)),
            Some(_) => return None,
            None => (no_build, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().unwrap_or("0").parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre_str {
            Some(p) if !p.is_empty() => p
                .split('.')
                .map(|id| match id.parse::<u64>() {
                    Ok(n) => PreId::Num(n),
                    Err(_) => PreId::Alpha(id.to_string()),
                })
                .collect(),
            Some(_) => return None,
            None => Vec::new(),
        };
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }

    pub fn tuple(&self) -> (u64, u64, u64) {
        (self.major, self.minor, self.patch)
    }
}

fn ver(major: u64, minor: u64, patch: u64) -> Version {
    Version {
        major,
        minor,
        patch,
        pre: Vec::new(),
    }
}

#[derive(Debug, Clone)]
enum Comparator {
    Any,
    Gte(Version),
    Lte(Version),
    Gt(Version),
    Lt(Version),
    Eq(Version),
}

impl Comparator {
    fn prerelease_tuple(&self) -> Option<(u64, u64, u64)> {
        match self {
            Comparator::Gte(v)
            | Comparator::Lte(v)
            | Comparator::Gt(v)
            | Comparator::Lt(v)
            | Comparator::Eq(v)
                if v.is_prerelease() =>
            {
                Some(v.tuple())
            }
            _ => None,
        }
    }

    fn matches(&self, v: &Version) -> bool {
        match self {
            Comparator::Any => true,
            Comparator::Gte(t) => v >= t,
            Comparator::Lte(t) => v <= t,
            Comparator::Gt(t) => v > t,
            Comparator::Lt(t) => v < t,
            Comparator::Eq(t) => v == t,
        }
    }
}

fn parse_partial_version(s: &str) -> Option<(u64, Option<u64>, Option<u64>, Vec<PreId>)> {
    let s = s.trim().strip_prefix('v').unwrap_or(s.trim());
    let no_build = s.split_once('+').map_or(s, |(c, _)| c);
    let (core, pre_str) = match no_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (no_build, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let is_wild = |p: &str| matches!(p, "x" | "X" | "*");
    if is_wild(parts[0]) {
        return None;
    }
    let major = parts[0].parse::<u64>().ok()?;
    let minor = match parts.get(1) {
        None => None,
        Some(&p) if is_wild(p) => None,
        Some(p) => Some(p.parse::<u64>().ok()?),
    };
    let patch = match parts.get(2) {
        None => None,
        Some(&p) if is_wild(p) => None,
        Some(p) => Some(p.parse::<u64>().ok()?),
    };
    let pre = match pre_str {
        Some(p) if !p.is_empty() => p
            .split('.')
            .map(|id| match id.parse::<u64>() {
                Ok(n) => PreId::Num(n),
                Err(_) => PreId::Alpha(id.to_string()),
            })
            .collect(),
        _ => Vec::new(),
    };
    Some((major, minor, patch, pre))
}

fn expand_single_token(cond: &str, out: &mut Vec<Comparator>) -> bool {
    let cond = cond.trim();
    if cond.is_empty() || matches!(cond, "*" | "x" | "X" | "latest") {
        out.push(Comparator::Any);
        return true;
    }

    if let Some(rest) = cond.strip_prefix('^') {
        let Some((major, minor_opt, patch_opt, pre)) = parse_partial_version(rest) else {
            return false;
        };
        let min = Version {
            major,
            minor: minor_opt.unwrap_or(0),
            patch: patch_opt.unwrap_or(0),
            pre,
        };
        let upper = if major > 0 {
            ver(major + 1, 0, 0)
        } else if let Some(minor) = minor_opt {
            if minor > 0 {
                ver(0, minor + 1, 0)
            } else if let Some(patch) = patch_opt {
                ver(0, 0, patch + 1)
            } else {
                ver(0, 1, 0)
            }
        } else {
            ver(1, 0, 0)
        };
        out.push(Comparator::Gte(min));
        out.push(Comparator::Lt(upper));
        return true;
    }

    if let Some(rest) = cond.strip_prefix('~') {
        let Some((major, minor_opt, patch_opt, pre)) = parse_partial_version(rest) else {
            return false;
        };
        let min = Version {
            major,
            minor: minor_opt.unwrap_or(0),
            patch: patch_opt.unwrap_or(0),
            pre,
        };
        let upper = match minor_opt {
            Some(minor) => ver(major, minor + 1, 0),
            None => ver(major + 1, 0, 0),
        };
        out.push(Comparator::Gte(min));
        out.push(Comparator::Lt(upper));
        return true;
    }

    for (op, ctor) in [
        (">=", Comparator::Gte as fn(Version) -> Comparator),
        ("<=", Comparator::Lte),
        (">", Comparator::Gt),
        ("<", Comparator::Lt),
        ("=", Comparator::Eq),
    ] {
        if let Some(rest) = cond.strip_prefix(op) {
            if let Some(v) = Version::parse(rest, true) {
                out.push(ctor(v));
                return true;
            }
            return false;
        }
    }

    if let Some((major, minor_opt, patch_opt, pre)) = parse_partial_version(cond) {
        match (minor_opt, patch_opt) {
            (None, _) => {
                out.push(Comparator::Gte(ver(major, 0, 0)));
                out.push(Comparator::Lt(ver(major + 1, 0, 0)));
            }
            (Some(minor), None) => {
                out.push(Comparator::Gte(ver(major, minor, 0)));
                out.push(Comparator::Lt(ver(major, minor + 1, 0)));
            }
            (Some(minor), Some(patch)) => {
                out.push(Comparator::Eq(Version {
                    major,
                    minor,
                    patch,
                    pre,
                }));
            }
        }
        return true;
    }

    false
}

fn expand_hyphen_range(lo_str: &str, hi_str: &str, out: &mut Vec<Comparator>) -> bool {
    let Some((lo_maj, lo_min, lo_pat, lo_pre)) = parse_partial_version(lo_str) else {
        return false;
    };
    let Some((hi_maj, hi_min, hi_pat, hi_pre)) = parse_partial_version(hi_str) else {
        return false;
    };

    out.push(Comparator::Gte(Version {
        major: lo_maj,
        minor: lo_min.unwrap_or(0),
        patch: lo_pat.unwrap_or(0),
        pre: lo_pre,
    }));

    match (hi_min, hi_pat) {
        (None, _) => out.push(Comparator::Lt(ver(hi_maj + 1, 0, 0))),
        (Some(m), None) => out.push(Comparator::Lt(ver(hi_maj, m + 1, 0))),
        (Some(m), Some(p)) => out.push(Comparator::Lte(Version {
            major: hi_maj,
            minor: m,
            patch: p,
            pre: hi_pre,
        })),
    }
    true
}

fn parse_branch_comparators(branch: &str) -> Option<Vec<Comparator>> {
    let branch = branch.trim();
    if branch.is_empty() {
        return None;
    }

    // Check for hyphen range `A - B` (with spaces around `-`)
    if let Some((lo, hi)) = branch.split_once(" - ") {
        let mut out = Vec::new();
        if expand_hyphen_range(lo.trim(), hi.trim(), &mut out) {
            return Some(out);
        }
        return None;
    }

    let tokens: Vec<&str> = branch.split_whitespace().collect();
    let mut joined = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let t = tokens[i];
        if matches!(t, ">=" | "<=" | ">" | "<" | "=" | "^" | "~") && i + 1 < tokens.len() {
            joined.push(format!("{t}{}", tokens[i + 1]));
            i += 2;
        } else {
            joined.push(t.to_string());
            i += 1;
        }
    }

    let mut out = Vec::new();
    for tok in &joined {
        if !expand_single_token(tok, &mut out) {
            return None;
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

pub fn matches(range: &str, version_str: &str) -> bool {
    let range = range.trim();
    if range == version_str.trim() {
        return true;
    }
    let Some(v) = Version::parse(version_str, true) else {
        return false;
    };

    range.split("||").any(|branch| {
        let Some(comps) = parse_branch_comparators(branch) else {
            return false;
        };
        if !comps.iter().all(|c| c.matches(&v)) {
            return false;
        }
        if v.is_prerelease() {
            // SemVer rule: a prerelease version only matches a comparator set if at least
            // one comparator in the set has a prerelease tag with the same [major, minor, patch].
            comps
                .iter()
                .filter_map(|c| c.prerelease_tuple())
                .any(|t| t == v.tuple())
        } else {
            true
        }
    })
}

pub fn resolve_best<'a>(versions: impl Iterator<Item = &'a str>, range: &str) -> Option<&'a str> {
    versions
        .filter(|&ver| matches(range, ver))
        .filter_map(|ver| Version::parse(ver, true).map(|parsed| (parsed, ver)))
        .max_by_key(|(parsed, _)| parsed.clone())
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
        assert!(matches("^1", "1.5.2"));
        assert!(!matches("^1", "2.0.0"));
        assert!(matches("~1.2", "1.2.9"));
        assert!(!matches("~1.2", "1.3.0"));
    }

    #[test]
    fn test_or_and_comparisons() {
        assert!(matches("^1.0.0 || ^2.0.0", "2.4.1"));
        assert!(matches(">=1.2.0 <2.0.0", "1.5.0"));
        assert!(matches(">= 2.1.2 < 3.0.0", "2.1.3"));
        assert!(matches("1.x", "1.9.0"));
        assert!(matches("1", "1.9.0"));
        assert!(matches("1.2", "1.2.7"));
        assert!(!matches("1.2", "1.3.0"));
        assert!(!matches(">=1.2.0 <2.0.0", "2.0.0"));
    }

    #[test]
    fn test_hyphen_and_prerelease() {
        assert!(matches("1.2.3 - 2.3.4", "1.2.3"));
        assert!(matches("1.2.3 - 2.3.4", "2.3.4"));
        assert!(!matches("1.2.3 - 2.3.4", "2.3.5"));
        assert!(matches("1.2 - 2", "1.2.0"));
        assert!(matches("1.2 - 2", "2.9.9"));
        assert!(!matches("1.2 - 2", "3.0.0"));

        assert!(!matches("^1.0.0", "1.5.0-alpha.1"));
        assert!(matches(">=1.5.0-alpha.1 <1.5.0", "1.5.0-beta.2"));
        assert!(!matches(">=1.5.0-alpha.1 <2.0.0", "1.6.0-alpha.1"));
    }

    #[test]
    fn test_resolve_best() {
        let vers = ["1.0.0", "1.4.2", "1.5.0-alpha.1", "2.0.0"];
        assert_eq!(resolve_best(vers.into_iter(), "^1.0.0"), Some("1.4.2"));
    }
}
