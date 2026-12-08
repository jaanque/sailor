// Registry module: coordinates resolution, HTTP client, tarball/store extraction, and maintenance.

mod bins;
mod http;
mod installer;
mod maintenance;
mod resolver;
mod security;
mod tarball;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_e2e;
mod types;

use std::sync::atomic::AtomicU64;

pub(super) const MAX_MANIFEST_BYTES: u64 = 50 * 1024 * 1024;
pub(super) const MAX_TARBALL_BYTES: u64 = 100 * 1024 * 1024;
pub(super) const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;
pub(super) const MAX_TAR_ENTRIES: usize = 50_000;
pub(super) const MAX_REDIRECTS: usize = 3;
pub(super) const CONCURRENCY: usize = 8;

pub(super) static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[allow(unused_imports)]
pub use bins::cleanup_broken_bins;
pub use http::fetch_manifest_uncached;
pub use maintenance::{check_outdated, prune_orphans};
pub use resolver::resolve_and_install;
pub use tarball::remove_path_if_exists;
#[allow(unused_imports)]
pub use types::{
    DistInfo, InstallOptions, OutdatedEntry, RegistryManifest, RootSpec, VersionInfo,
    is_valid_pkg_name, parse_dep_spec, parse_spec, resolve_version,
};
