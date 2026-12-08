// HTTP registry client for fetching/prefetching manifests and streaming tarballs to disk.

use super::security::{select_integrity_spec, validate_tarball_url};
use super::{
    CONCURRENCY, DistInfo, InstallOptions, MAX_MANIFEST_BYTES, MAX_REDIRECTS, MAX_TARBALL_BYTES,
    RegistryManifest, is_valid_pkg_name,
};
use ring::digest;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn encode_pkg_url(registry: &str, name: &str) -> String {
    let encoded = if name.starts_with('@') {
        name.replacen('/', "%2F", 1)
    } else {
        name.to_string()
    };
    format!("{registry}/{encoded}")
}

pub(super) fn make_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .redirects(0)
        .build()
}

pub fn fetch_manifest_uncached(
    agent: &ureq::Agent,
    name: &str,
    options: &InstallOptions,
) -> Result<RegistryManifest, String> {
    if !is_valid_pkg_name(name) {
        return Err(format!("invalid package name '{name}'"));
    }
    let registry = options.config.registry_for_pkg(name);
    if let Some(cached) = options.cache.get_manifest(registry, name, options.offline) {
        let parsed = serde_json::from_slice::<RegistryManifest>(&cached);
        drop(cached);
        if let Ok(manifest) = parsed {
            return Ok(manifest);
        }
    }
    if options.offline {
        return Err(format!("package '{name}' not found in offline cache"));
    }

    let url = encode_pkg_url(registry, name);
    let mut req = agent
        .get(&url)
        .set("Accept", "application/vnd.npm.install-v1+json");
    if let Some(token) = options.config.auth_token_for_url(&url) {
        req = req.set("Authorization", &format!("Bearer {token}"));
    }
    let resp = req.call().map_err(|e| format!("GET {url} failed: {e}"))?;
    let mut body = Vec::new();
    resp.into_reader()
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|e| format!("read {url} failed: {e}"))?;
    if body.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!("manifest from {url} exceeds maximum allowed size"));
    }
    options.cache.put_manifest(registry, name, &body);
    serde_json::from_slice(&body).map_err(|e| format!("invalid JSON from {url}: {e}"))
}

pub(super) fn prefetch_manifests(
    agent: &ureq::Agent,
    cache: &mut HashMap<String, RegistryManifest>,
    names: &[String],
    options: &InstallOptions,
) {
    let missing: Vec<String> = names
        .iter()
        .filter(|n| !cache.contains_key(n.as_str()) && is_valid_pkg_name(n))
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if missing.len() <= 1 {
        return;
    }

    let next_idx = AtomicUsize::new(0);
    let worker_count = CONCURRENCY.min(missing.len());
    let results: Vec<(String, Result<RegistryManifest, String>)> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..worker_count)
            .map(|_| {
                let next_ref = &next_idx;
                let missing_ref = &missing;
                s.spawn(move || {
                    let mut local = Vec::new();
                    loop {
                        let i = next_ref.fetch_add(1, Ordering::Relaxed);
                        if i >= missing_ref.len() {
                            break;
                        }
                        let name = &missing_ref[i];
                        let res = fetch_manifest_uncached(agent, name, options);
                        local.push((name.clone(), res));
                    }
                    local
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect()
    });
    for (name, res) in results {
        if let Ok(m) = res {
            cache.insert(name, m);
        }
    }
}

/// Streams a tarball from HTTPS into `dest_file` while computing and verifying its digest
/// in a fixed 32 KB buffer, avoiding buffering the entire archive in RAM.
pub(super) fn download_and_verify_tarball_to_file(
    agent: &ureq::Agent,
    dist: &DistInfo,
    dest_file: &Path,
    options: &InstallOptions,
) -> Result<(), String> {
    let (algorithm, expected, label) = select_integrity_spec(dist)?;
    let mut current = validate_tarball_url(&dist.tarball)?;
    for _ in 0..=MAX_REDIRECTS {
        let mut req = agent.get(current.as_str());
        if let Some(token) = options.config.auth_token_for_url(current.as_str()) {
            req = req.set("Authorization", &format!("Bearer {token}"));
        }
        let resp = req
            .call()
            .map_err(|e| format!("download {current} failed: {e}"))?;
        if (300..400).contains(&resp.status()) {
            let loc = resp
                .header("location")
                .ok_or_else(|| format!("redirect without Location header from {current}"))?;
            let next = current
                .join(loc)
                .map_err(|e| format!("invalid redirect URL '{loc}': {e}"))?;
            current = validate_tarball_url(next.as_str())?;
            continue;
        }

        let file =
            File::create(dest_file).map_err(|e| format!("create {}: {e}", dest_file.display()))?;
        let mut writer = BufWriter::new(file);
        let mut reader = resp.into_reader().take(MAX_TARBALL_BYTES + 1);
        let mut ctx = digest::Context::new(algorithm);
        let mut buf = [0u8; 32 * 1024];
        let mut total: u64 = 0;

        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("read tarball {current} failed: {e}"))?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > MAX_TARBALL_BYTES {
                return Err(format!("tarball {current} exceeds maximum allowed size"));
            }
            ctx.update(&buf[..n]);
            writer
                .write_all(&buf[..n])
                .map_err(|e| format!("write {}: {e}", dest_file.display()))?;
        }
        writer
            .flush()
            .map_err(|e| format!("flush {}: {e}", dest_file.display()))?;

        let actual = ctx.finish();
        if actual.as_ref() != expected.as_slice() {
            return Err(format!(
                "integrity check failed for {label}: tarball digest mismatch"
            ));
        }
        return Ok(());
    }
    Err(format!("too many redirects downloading {}", dist.tarball))
}
