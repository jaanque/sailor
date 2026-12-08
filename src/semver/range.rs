// SemVer 2.0 range parsing: comparators, partial versions, hyphen ranges, and `||` branches.

use super::{PreId, Version, ver};

#[derive(Debug, Clone)]
pub(super) enum Comparator {
    Any,
    Gte(Version),
    Lte(Version),
    Gt(Version),
    Lt(Version),
    Eq(Version),
}

impl Comparator {
    pub fn prerelease_tuple(&self) -> Option<(u64, u64, u64)> {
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

    pub fn matches(&self, v: &Version) -> bool {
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

pub(super) fn parse_branch_comparators(branch: &str) -> Option<Vec<Comparator>> {
    let branch = branch.trim();
    if branch.is_empty() {
        return None;
    }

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
