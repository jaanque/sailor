// SSRF URL/IP validation and streaming SHA integrity verification.

use super::DistInfo;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ring::digest;
use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr};
use url::{Host, Url};

fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 0b0100_0000;
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || is_cgnat
}

fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    let seg0 = ip.segments()[0];
    let is_unique_local = (seg0 & 0xfe00) == 0xfc00;
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_forbidden_ipv4(v4);
    }
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || is_unique_local
        || is_link_local
}

pub(super) fn validate_tarball_url(raw: &str) -> Result<Url, String> {
    let parsed = Url::parse(raw).map_err(|e| format!("invalid tarball URL '{raw}': {e}"))?;
    if parsed.scheme() != "https" {
        return Err(format!("refusing non-HTTPS tarball URL: {raw}"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "refusing tarball URL with embedded credentials: {raw}"
        ));
    }
    match parsed.host() {
        Some(Host::Domain(domain)) => {
            let d = domain.trim_end_matches('.').to_ascii_lowercase();
            if d.is_empty()
                || d == "localhost"
                || d.ends_with(".localhost")
                || d.ends_with(".local")
                || d.ends_with(".internal")
            {
                return Err(format!("refusing local/internal tarball host: {raw}"));
            }
        }
        Some(Host::Ipv4(ip)) => {
            if is_forbidden_ipv4(ip) {
                return Err(format!("refusing private/loopback tarball IP: {raw}"));
            }
        }
        Some(Host::Ipv6(ip)) => {
            if is_forbidden_ipv6(ip) {
                return Err(format!("refusing private/loopback tarball IP: {raw}"));
            }
        }
        None => return Err(format!("tarball URL missing host: {raw}")),
    }
    Ok(parsed)
}

fn decode_hex_sha1(hex: &str) -> Result<[u8; 20], String> {
    let hex = hex.trim();
    if hex.len() != 40 {
        return Err("invalid shasum length".into());
    }
    let mut out = [0u8; 20];
    for (i, chunk) in hex.as_bytes().chunks_exact(2).enumerate() {
        let s = std::str::from_utf8(chunk).map_err(|_| "invalid shasum encoding")?;
        out[i] = u8::from_str_radix(s, 16).map_err(|_| "invalid shasum hex")?;
    }
    Ok(out)
}

pub(super) fn select_integrity_spec(
    dist: &DistInfo,
) -> Result<(&'static digest::Algorithm, Vec<u8>, &'static str), String> {
    if let Some(integrity) = &dist.integrity {
        for token in integrity.split_whitespace() {
            let Some((alg, b64)) = token.split_once('-') else {
                continue;
            };
            let algorithm = match alg {
                "sha512" => &digest::SHA512,
                "sha384" => &digest::SHA384,
                "sha256" => &digest::SHA256,
                _ => continue,
            };
            let expected = BASE64
                .decode(b64)
                .map_err(|e| format!("invalid base64 in integrity '{integrity}': {e}"))?;
            let label = match alg {
                "sha512" => "sha512",
                "sha384" => "sha384",
                _ => "sha256",
            };
            return Ok((algorithm, expected, label));
        }
        return Err(format!("unsupported integrity algorithm in '{integrity}'"));
    }

    if let Some(shasum) = &dist.shasum {
        let expected = decode_hex_sha1(shasum)?;
        return Ok((&digest::SHA1_FOR_LEGACY_USE_ONLY, expected.to_vec(), "sha1"));
    }

    Err("refusing package without dist.integrity or dist.shasum".into())
}

#[cfg(test)]
pub(super) fn verify_tarball_integrity(bytes: &[u8], dist: &DistInfo) -> Result<(), String> {
    let (algorithm, expected, label) = select_integrity_spec(dist)?;
    let actual = digest::digest(algorithm, bytes);
    if actual.as_ref() != expected.as_slice() {
        return Err(format!(
            "integrity check failed for {label}: tarball digest mismatch"
        ));
    }
    Ok(())
}

pub(super) fn verify_tarball_reader<R: Read>(mut reader: R, dist: &DistInfo) -> Result<(), String> {
    let (algorithm, expected, label) = select_integrity_spec(dist)?;
    let mut ctx = digest::Context::new(algorithm);
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("read tarball for verification failed: {e}"))?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    let actual = ctx.finish();
    if actual.as_ref() != expected.as_slice() {
        return Err(format!(
            "integrity check failed for {label}: tarball digest mismatch"
        ));
    }
    Ok(())
}
