// Unit tests for spec parsing, URL validation, integrity checks, tar security, and `.bin` linking.

use super::bins::link_bins;
use super::security::{validate_tarball_url, verify_tarball_integrity};
use super::tarball::unpack_tarball_bytes;
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ring::digest;
use std::fs;
use tar::EntryType;

pub(super) fn build_targz(entries: &[(&str, &[u8], EntryType, u32)]) -> Vec<u8> {
    use flate2::{Compression, write::GzEncoder};
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut builder = tar::Builder::new(&mut gz);
        for (path, data, etype, mode) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(*etype);
            header.set_mode(*mode);
            header.set_size(data.len() as u64);
            header.set_cksum();
            builder.append_data(&mut header, *path, *data).unwrap();
        }
        builder.finish().unwrap();
    }
    gz.finish().unwrap()
}

#[test]
fn test_parse_spec_and_alias() {
    assert_eq!(parse_spec("lodash"), ("lodash", None));
    assert_eq!(parse_spec("lodash@^4.17.0"), ("lodash", Some("^4.17.0")));
    assert_eq!(parse_spec("@types/node"), ("@types/node", None));
    assert_eq!(
        parse_spec("@types/node@20.0.0"),
        ("@types/node", Some("20.0.0"))
    );
    assert_eq!(
        parse_dep_spec("my-lodash", "npm:lodash@^4.17.0"),
        ("lodash".into(), "^4.17.0".into())
    );
}

#[test]
fn test_valid_pkg_name() {
    assert!(is_valid_pkg_name("express"));
    assert!(is_valid_pkg_name("@types/node"));
    assert!(is_valid_pkg_name("lodash.merge"));
    assert!(!is_valid_pkg_name("../etc"));
    assert!(!is_valid_pkg_name("/etc/passwd"));
    assert!(!is_valid_pkg_name(".hidden"));
    assert!(!is_valid_pkg_name("_private"));
    assert!(!is_valid_pkg_name("@scope/a/b"));
    assert!(!is_valid_pkg_name("foo?bar=1"));
    assert!(!is_valid_pkg_name("foo#frag"));
    assert!(!is_valid_pkg_name("foo%2fbar"));
    assert!(!is_valid_pkg_name("Express"));
    assert!(!is_valid_pkg_name("foo\0bar"));
    assert!(!is_valid_pkg_name(&"a".repeat(215)));
}

#[test]
fn test_validate_tarball_url() {
    assert!(
        validate_tarball_url("https://registry.npmjs.org/lodash/-/lodash-4.17.21.tgz").is_ok()
    );
    assert!(validate_tarball_url("http://registry.npmjs.org/lodash.tgz").is_err());
    assert!(validate_tarball_url("https://user:pass@registry.npmjs.org/a.tgz").is_err());
    assert!(validate_tarball_url("https://localhost/a.tgz").is_err());
    assert!(validate_tarball_url("https://127.0.0.1/a.tgz").is_err());
    assert!(validate_tarball_url("https://169.254.169.254/latest/meta-data/").is_err());
    assert!(validate_tarball_url("https://10.0.0.1/a.tgz").is_err());
    assert!(validate_tarball_url("https://[::1]/a.tgz").is_err());
}

#[test]
fn test_verify_tarball_integrity() {
    let payload = b"hello sailor tarball";
    let sha512_b64 = BASE64.encode(digest::digest(&digest::SHA512, payload).as_ref());
    let sha256_b64 = BASE64.encode(digest::digest(&digest::SHA256, payload).as_ref());
    let sha1_hex: String = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, payload)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();

    let ok_sri = DistInfo {
        tarball: "https://registry.npmjs.org/a.tgz".into(),
        integrity: Some(format!("sha512-{sha512_b64}")),
        shasum: None,
    };
    assert!(verify_tarball_integrity(payload, &ok_sri).is_ok());

    let ok_sha256 = DistInfo {
        tarball: "https://registry.npmjs.org/a.tgz".into(),
        integrity: Some(format!("sha256-{sha256_b64}")),
        shasum: None,
    };
    assert!(verify_tarball_integrity(payload, &ok_sha256).is_ok());

    let bad_sri = DistInfo {
        tarball: "https://registry.npmjs.org/a.tgz".into(),
        integrity: Some(format!("sha512-{sha512_b64}")),
        shasum: None,
    };
    assert!(verify_tarball_integrity(b"tampered", &bad_sri).is_err());

    let ok_shasum = DistInfo {
        tarball: "https://registry.npmjs.org/a.tgz".into(),
        integrity: None,
        shasum: Some(sha1_hex),
    };
    assert!(verify_tarball_integrity(payload, &ok_shasum).is_ok());

    let missing = DistInfo {
        tarball: "https://registry.npmjs.org/a.tgz".into(),
        integrity: None,
        shasum: None,
    };
    assert!(verify_tarball_integrity(payload, &missing).is_err());
}

#[test]
fn test_unpack_tarball_security() {
    let base = std::env::temp_dir().join(format!("sailor-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);

    let dest_ok = base.join("ok");
    let good_tgz = build_targz(&[(
        "package/bin/cli.js",
        b"#!/usr/bin/env node\n",
        EntryType::Regular,
        0o4755,
    )]);
    assert!(unpack_tarball_bytes(&good_tgz, &dest_ok).is_ok());
    assert!(dest_ok.join("bin/cli.js").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dest_ok.join("bin/cli.js"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o755);
    }

    let dest_bad = base.join("bad");
    let mut bad_tgz = Vec::new();
    {
        use flate2::{Compression, write::GzEncoder};
        let mut gz = GzEncoder::new(&mut bad_tgz, Compression::default());
        {
            let mut builder = tar::Builder::new(&mut gz);
            let mut header = tar::Header::new_gnu();
            header.set_size(4);
            header.set_mode(0o644);
            header.set_entry_type(EntryType::Regular);
            let raw_name = b"package/../../evil.txt";
            let h_bytes = header.as_mut_bytes();
            h_bytes[..raw_name.len()].copy_from_slice(raw_name);
            header.set_cksum();
            builder.append(&header, &b"evil"[..]).unwrap();
            builder.finish().unwrap();
        }
        gz.finish().unwrap();
    }
    assert!(unpack_tarball_bytes(&bad_tgz, &dest_bad).is_err());
    assert!(!dest_bad.exists());

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn test_link_bins_prevents_hijack_and_dir_link() {
    let base = std::env::temp_dir().join(format!("sailor-bins-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let bin_dir = base.join("node_modules/.bin");
    let pkg1 = base.join("node_modules/pkg1");
    let pkg2 = base.join("node_modules/pkg2");
    fs::create_dir_all(&pkg1).unwrap();
    fs::create_dir_all(&pkg2).unwrap();

    fs::write(pkg1.join("cli.js"), b"pkg1").unwrap();
    fs::write(
        pkg1.join("package.json"),
        r#"{"name":"pkg1","version":"1.0.0","bin":{"mycli":"./cli.js","dirbin":"."}}"#,
    )
    .unwrap();

    fs::write(pkg2.join("evil.js"), b"pkg2").unwrap();
    fs::write(
        pkg2.join("package.json"),
        r#"{"name":"pkg2","version":"1.0.0","bin":{"mycli":"./evil.js"}}"#,
    )
    .unwrap();

    link_bins(&pkg1, "pkg1", &bin_dir).unwrap();
    link_bins(&pkg2, "pkg2", &bin_dir).unwrap();

    assert!(!bin_dir.join("dirbin").exists());
    let content = fs::read_to_string(bin_dir.join("mycli")).unwrap();
    assert_eq!(content, "pkg1");

    let _ = fs::remove_dir_all(&base);
}
