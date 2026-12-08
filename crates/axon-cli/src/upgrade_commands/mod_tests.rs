use super::{
    ReleaseAsset, is_newer_version, parse_sha256_for_name, safe_asset_filename,
    select_platform_asset_name,
};

#[test]
fn compares_semver_prerelease_correctly() {
    assert!(!is_newer_version("0.0.8-beta.1", "0.0.8"));
    assert!(is_newer_version("0.0.8", "0.0.8-beta.1"));
    assert!(!is_newer_version("1.0.0", "1.0"));
    assert!(is_newer_version("1.0.1", "1.0"));
}

#[test]
fn rejects_dot_and_traversal_asset_filenames() {
    assert!(safe_asset_filename("axon-0.0.9.zip").is_ok());
    assert!(safe_asset_filename(".").is_err());
    assert!(safe_asset_filename("..").is_err());
    assert!(safe_asset_filename(".hidden").is_err());
    assert!(safe_asset_filename("../evil").is_err());
}

#[test]
fn select_platform_asset_ignores_sha256_and_msi_and_desktop() {
    let assets = vec![
        ReleaseAsset {
            name: "axon-0.0.9-x86_64-pc-windows-msvc.zip.sha256".to_owned(),
            browser_download_url: "https://example.com/a.sha256".to_owned(),
            size: Some(64),
        },
        ReleaseAsset {
            name: "axon-0.0.9-x86_64-pc-windows-msvc.msi".to_owned(),
            browser_download_url: "https://example.com/a.msi".to_owned(),
            size: Some(1000),
        },
        ReleaseAsset {
            name: "axon-desktop-0.0.9-x86_64-pc-windows-msvc.zip".to_owned(),
            browser_download_url: "https://example.com/d.zip".to_owned(),
            size: Some(1000),
        },
        ReleaseAsset {
            name: "axon-0.0.9-x86_64-pc-windows-msvc.zip".to_owned(),
            browser_download_url: "https://example.com/a.zip".to_owned(),
            size: Some(1000),
        },
    ];
    let picked =
        select_platform_asset_name(&assets, "x86_64-pc-windows-msvc").expect("应选中 CLI zip");
    assert_eq!(picked, "axon-0.0.9-x86_64-pc-windows-msvc.zip");
}

#[test]
fn parses_sha256sums_skipping_non_hash_lines() {
    let text =
        "# header\n0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  ./axon.zip\n";
    assert_eq!(
        parse_sha256_for_name(text, "axon.zip").as_deref(),
        Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
    );
}
