use super::{
    Channel, is_github_auth_host, is_newer, is_trusted_github_url, parse_sha256_for_name,
    repository_slug, split_version, truncate_notes,
};

#[test]
fn channel_selects_the_right_asset() {
    assert!(Channel::Mobile.accepts(
        "https://github.com/axoncraft/axon/releases/download/v0.0.6/axon-0.0.6-universal.apk"
    ));
    assert!(
        !Channel::Mobile.accepts(
            "https://github.com/axoncraft/axon/releases/download/v0.0.6/axon-0.0.6-x64.msi"
        )
    );
    assert!(
        Channel::Desktop.accepts(
            "https://github.com/axoncraft/axon/releases/download/v0.0.6/axon-0.0.6-x64.msi"
        )
    );
    assert!(
        Channel::Desktop.accepts(
            "https://github.com/axoncraft/axon/releases/download/v0.0.6/axon-0.0.6-x64.zip"
        )
    );
    assert!(!Channel::Desktop.accepts(
        "https://github.com/axoncraft/axon/releases/download/v0.0.6/axon-0.0.6-universal.apk"
    ));
    assert!(Channel::Cli.accepts(
        "https://github.com/axoncraft/axon/releases/download/v0.0.6/axon-0.0.6-linux-x64.tar.gz"
    ));
    assert!(Channel::Mobile.accepts(
        "https://github.com/axoncraft/axon/releases/download/v0.0.6/AXON-0.0.6-UNIVERSAL.APK"
    ));
}

#[test]
fn channel_parsing_falls_back_to_desktop() {
    assert_eq!(Channel::parse(Some("mobile")), Channel::Mobile);
    assert_eq!(Channel::parse(Some(" Android ")), Channel::Mobile);
    assert_eq!(Channel::parse(Some("cli")), Channel::Cli);
    assert_eq!(Channel::parse(Some("desktop")), Channel::Desktop);
    assert_eq!(Channel::parse(None), Channel::Desktop);
    assert_eq!(Channel::parse(Some("nonsense")), Channel::Desktop);
}

#[test]
fn version_comparison_handles_tags_and_lengths() {
    assert_eq!(split_version("v1.2.3").0, vec![1, 2, 3]);
    assert_eq!(split_version("  V1.2.3 ").0, vec![1, 2, 3]);
    assert!(is_newer("v0.2.0", "0.1.0"));
    assert!(is_newer("1.0.1", "1.0"));
    assert!(!is_newer("v0.1.0", "0.1.0"));
    assert!(!is_newer(" V0.1.0 ", "0.1.0"));
    assert!(!is_newer("v0.0.9", "0.1.0"));
    assert!(!is_newer("0.0.5-beta.1", "0.0.5"));
}

#[test]
fn repository_slug_comes_from_build_metadata() {
    let slug = repository_slug().expect("工作区元数据应带仓库地址");
    assert_eq!(slug, "axoncraft/axon");
}

#[test]
fn parses_sha256sums_formats_and_skips_comment_lines() {
    let sums = "\
        #checksums\n\
        ---\n\
        0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  ./axon-0.0.8-aarch64.apk\n\
        fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210 *axon-0.0.8-x86_64.zip\n\
        invalid  ./broken.apk\n";
    assert_eq!(
        parse_sha256_for_name(sums, "axon-0.0.8-aarch64.apk").as_deref(),
        Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
    );
    assert_eq!(
        parse_sha256_for_name(sums, "axon-0.0.8-x86_64.zip").as_deref(),
        Some("fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210")
    );
    assert!(parse_sha256_for_name(sums, "broken.apk").is_none());
    assert!(parse_sha256_for_name(sums, "missing.apk").is_none());
}

#[test]
fn validates_trusted_github_urls_only() {
    assert!(is_trusted_github_url(
        "https://api.github.com/repos/axoncraft/axon/releases/latest"
    ));
    assert!(is_trusted_github_url(
        "https://github.com/axoncraft/axon/releases/download/v0.0.8/a.apk"
    ));
    assert!(is_trusted_github_url(
        "https://objects.githubusercontent.com/github-production-release-asset/1"
    ));
    assert!(!is_trusted_github_url("http://github.com/axoncraft/axon"));
    assert!(!is_trusted_github_url("https://evil.example.com/a.apk"));
    assert!(is_github_auth_host("https://api.github.com/a"));
    assert!(!is_github_auth_host(
        "https://objects.githubusercontent.com/a"
    ));
}

#[test]
fn truncates_long_release_notes() {
    let short = "  hello  ";
    assert_eq!(truncate_notes(short), "hello");
    let long = "a".repeat(4500);
    let out = truncate_notes(&long);
    assert!(out.ends_with('…'));
    assert_eq!(out.chars().count(), 4001);
}
