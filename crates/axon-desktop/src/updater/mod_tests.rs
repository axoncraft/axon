use super::{
    DesktopUpdater, UpdatePhase, apply_plan_to_snapshot, compute_percent, matches_version,
};
use crate::release_assets::{ReleaseAssetPlan, ReleasePlan};

fn sample_plan(with_hashes: bool) -> ReleasePlan {
    let sha = if with_hashes {
        "a".repeat(64)
    } else {
        String::new()
    };
    ReleasePlan {
        current: "0.0.8".to_owned(),
        latest: "v0.0.9".to_owned(),
        version: "0.0.9".to_owned(),
        update_available: true,
        release_url: "https://github.com/axoncraft/axon/releases/tag/v0.0.9".to_owned(),
        browser_download_url: "https://github.com/axoncraft/axon/releases/download/v0.0.9/axon.msi"
            .to_owned(),
        published_at: String::new(),
        release_notes: String::new(),
        backend_asset: Some(ReleaseAssetPlan {
            name: "axon.zip".to_owned(),
            browser_download_url:
                "https://github.com/axoncraft/axon/releases/download/v0.0.9/axon.zip".to_owned(),
            api_url: String::new(),
            size: 100,
            sha256: sha.clone(),
        }),
        desktop_asset: Some(ReleaseAssetPlan {
            name: "axon-desktop.zip".to_owned(),
            browser_download_url:
                "https://github.com/axoncraft/axon/releases/download/v0.0.9/axon-desktop.zip"
                    .to_owned(),
            api_url: String::new(),
            size: 200,
            sha256: sha,
        }),
        managed_install: true,
    }
}

#[test]
fn percent_and_version_matching_are_bounded() {
    assert_eq!(compute_percent(0, 0), 0);
    assert_eq!(compute_percent(50, 100), 50);
    assert_eq!(compute_percent(150, 100), 100);
    assert!(matches_version("v0.0.9", "0.0.9"));
    assert!(!matches_version("v0.0.9", "0.0.8"));
}

#[test]
fn rejects_download_when_version_does_not_match_candidate() {
    let updater = DesktopUpdater::new();
    {
        let mut guard = updater.inner.lock().expect("锁");
        guard.candidate_plan = Some(sample_plan(true));
        let inner = &mut *guard;
        apply_plan_to_snapshot(
            &mut inner.snapshot,
            inner.candidate_plan.as_ref().expect("plan"),
        );
    }

    let stale = updater
        .start_download("0.0.8")
        .expect_err("过期版本号必须拒绝");
    assert!(stale.contains("过期"));
    assert_eq!(updater.snapshot().phase, UpdatePhase::Available);
    assert!(updater.snapshot().in_app_supported);
    assert!(updater.snapshot().has_checked);
}

#[test]
fn rejects_download_when_sha256_missing_and_marks_in_app_unsupported() {
    let updater = DesktopUpdater::new();
    {
        let mut guard = updater.inner.lock().expect("锁");
        guard.candidate_plan = Some(sample_plan(false));
        let inner = &mut *guard;
        apply_plan_to_snapshot(
            &mut inner.snapshot,
            inner.candidate_plan.as_ref().expect("plan"),
        );
    }

    assert!(!updater.snapshot().in_app_supported);
    let err = updater
        .start_download("0.0.9")
        .expect_err("缺少 SHA-256 必须拒绝应用内下载");
    assert!(err.contains("SHA-256"));
}

#[test]
fn allows_retry_install_after_install_error_and_rejects_missing_app_handle_cleanly() {
    let updater = DesktopUpdater::new();
    {
        let mut guard = updater.inner.lock().expect("锁");
        guard.candidate_plan = Some(sample_plan(true));
        let inner = &mut *guard;
        apply_plan_to_snapshot(
            &mut inner.snapshot,
            inner.candidate_plan.as_ref().expect("plan"),
        );
        inner.snapshot.phase = UpdatePhase::Error;
        inner.snapshot.failed_operation = "install".to_owned();
        inner.snapshot.error = "上次切换失败".to_owned();
    }

    let err = updater
        .install(None, "0.0.9", true)
        .expect_err("无 AppHandle 应返回不支持应用内重启而非拒绝 Error(install) 阶段");
    assert!(
        err.contains("不支持应用内重启"),
        "应允许从 Error(install) 进入安装流程: {err}"
    );
}
