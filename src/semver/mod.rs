// SemVer 2.0 version struct, ordering, range matching, and best-match resolution.

mod range;

use range::parse_branch_comparators;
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
                (true, false) => Ordering::Greater,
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

pub(super) fn ver(major: u64, minor: u64, patch: u64) -> Version {
    Version {
        major,
        minor,
        patch,
        pre: Vec::new(),
    }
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
