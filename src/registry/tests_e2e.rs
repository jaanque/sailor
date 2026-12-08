// End-to-end integration test covering conflict nesting, symlinks, lockfile, offline cache, and pruning.

use super::tests::build_targz;
use super::*;
use crate::cache::DiskCache;
use crate::lockfile::LOCKFILE_NAME;
use crate::package::PackageJson;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ring::digest;
use std::fs;
use tar::EntryType;

fn make_pkg_tgz(name: &str, version: &str, bin_name: Option<&str>) -> (Vec<u8>, String) {
    let pkg_json = if let Some(bin) = bin_name {
        format!(r#"{{"name":"{name}","version":"{version}","bin":{{"{bin}":"./cli.js"}}}}"#)
    } else {
        format!(r#"{{"name":"{name}","version":"{version}"}}"#)
    };
    let mut entries: Vec<(&str, &[u8], EntryType, u32)> = vec![(
        "package/package.json",
        pkg_json.as_bytes(),
        EntryType::Regular,
        0o644,
    )];
    if bin_name.is_some() {
        entries.push((
            "package/cli.js",
            b"#!/usr/bin/env node\nconsole.log('ok');\n",
            EntryType::Regular,
            0o755,
        ));
    }
    let bytes = build_targz(&entries);
    let sha512 = BASE64.encode(digest::digest(&digest::SHA512, &bytes).as_ref());
    (bytes, format!("sha512-{sha512}"))
}

#[test]
fn test_e2e_conflict_nesting_lockfile_offline_and_prune() {
    let base = std::env::temp_dir().join(format!("sailor-e2e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let proj = base.join("proj");
    let cache_dir = base.join("cache");
    fs::create_dir_all(&proj).unwrap();

    let (tgz_a, sri_a) = make_pkg_tgz("pkg-a", "1.0.0", Some("a-cli"));
    let (tgz_b, sri_b) = make_pkg_tgz("pkg-b", "1.0.0", None);
    let (tgz_s1, sri_s1) = make_pkg_tgz("shared", "1.2.0", None);
    let (tgz_s2, sri_s2) = make_pkg_tgz("shared", "2.1.0", None);

    let url = "https://registry.npmjs.org";
    let cache = DiskCache::at(cache_dir);
    cache.put_tarball(&sri_a, &tgz_a);
    cache.put_tarball(&sri_b, &tgz_b);
    cache.put_tarball(&sri_s1, &tgz_s1);
    cache.put_tarball(&sri_s2, &tgz_s2);

    cache.put_manifest(
        url,
        "pkg-a",
        format!(
            r#"{{"dist-tags":{{"latest":"1.0.0"}},"versions":{{"1.0.0":{{"version":"1.0.0","dependencies":{{"shared":"^1.0.0"}},"dist":{{"tarball":"{url}/tgz/pkg-a.tgz","integrity":"{sri_a}"}}}}}}}}"#
        )
        .as_bytes(),
    );
    cache.put_manifest(
        url,
        "pkg-b",
        format!(
            r#"{{"dist-tags":{{"latest":"1.0.0"}},"versions":{{"1.0.0":{{"version":"1.0.0","dependencies":{{"shared":"^2.0.0"}},"dist":{{"tarball":"{url}/tgz/pkg-b.tgz","integrity":"{sri_b}"}}}}}}}}"#
        )
        .as_bytes(),
    );
    cache.put_manifest(
        url,
        "shared",
        format!(
            r#"{{"dist-tags":{{"latest":"2.1.0"}},"versions":{{"1.2.0":{{"version":"1.2.0","dist":{{"tarball":"{url}/tgz/shared-1.tgz","integrity":"{sri_s1}"}}}},"2.1.0":{{"version":"2.1.0","dist":{{"tarball":"{url}/tgz/shared-2.tgz","integrity":"{sri_s2}"}}}}}}}}"#
        )
        .as_bytes(),
    );

    let mut opts = InstallOptions::from_env(&proj, Some(url));
    opts.cache = cache;
    opts.offline = true;
    opts.quiet = true;
    opts.ignore_scripts = true;

    let roots = vec![
        RootSpec {
            alias: "pkg-a".into(),
            pkg_name: "pkg-a".into(),
            range: "^1.0.0".into(),
            is_dev: false,
            is_optional: false,
        },
        RootSpec {
            alias: "pkg-b".into(),
            pkg_name: "pkg-b".into(),
            range: "^1.0.0".into(),
            is_dev: false,
            is_optional: false,
        },
        RootSpec {
            alias: "opt-missing".into(),
            pkg_name: "opt-missing".into(),
            range: "^1.0.0".into(),
            is_dev: false,
            is_optional: true,
        },
    ];

    let res = resolve_and_install(&proj, &roots, false, &opts).unwrap();
    assert_eq!(res.len(), 2);

    assert!(
        fs::symlink_metadata(proj.join("node_modules/pkg-a"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        fs::symlink_metadata(proj.join("node_modules/shared"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        fs::symlink_metadata(proj.join("node_modules/pkg-b/node_modules/shared"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let root_shared = PackageJson::load(&proj.join("node_modules/shared/package.json")).unwrap();
    assert_eq!(root_shared.version.as_deref(), Some("1.2.0"));
    let nested_shared =
        PackageJson::load(&proj.join("node_modules/pkg-b/node_modules/shared/package.json"))
            .unwrap();
    assert_eq!(nested_shared.version.as_deref(), Some("2.1.0"));
    assert!(proj.join("node_modules/.bin/a-cli").exists());
    assert!(proj.join(LOCKFILE_NAME).exists());

    fs::remove_dir_all(proj.join("node_modules")).unwrap();
    opts.frozen_lockfile = true;
    resolve_and_install(&proj, &roots, false, &opts).unwrap();
    assert!(proj.join("node_modules/pkg-a/package.json").exists());
    assert!(proj.join("node_modules/pkg-b/node_modules/shared/package.json").exists());

    let mut drifted_roots = roots.clone();
    drifted_roots.push(RootSpec {
        alias: "pkg-c".into(),
        pkg_name: "pkg-c".into(),
        range: "^1.0.0".into(),
        is_dev: false,
        is_optional: false,
    });
    assert!(resolve_and_install(&proj, &drifted_roots, false, &opts).is_err());

    let mut pkg_json = PackageJson::default_for_dir("proj");
    pkg_json.dependencies.insert("pkg-b".into(), "^1.0.0".into());
    remove_path_if_exists(&proj.join("node_modules/pkg-a")).unwrap();
    let pruned = prune_orphans(&proj, &pkg_json).unwrap();
    assert!(pruned.iter().any(|p| p == "node_modules/pkg-a"));
    assert!(pruned.iter().any(|p| p == "node_modules/shared"));
    assert!(!proj.join("node_modules/.bin/a-cli").exists());

    let _ = fs::remove_dir_all(&base);
}
