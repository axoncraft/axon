use std::collections::HashMap;
use std::fs;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use axon_config::{AxonConfig, ConfigLoader, set_provider_credential};
use axon_geolocation::{GeoCoordinates, GeoPositionSource, GeocodeProvider, now_unix_ms};
use serde_json::json;

use super::{
    is_expected_ip_source_filter, location_status, parse_client_sample, resolve_client_coords,
    resolve_turn_locations,
};
use crate::location_cache::{
    DAEMON_HARD_FAILURE_BACKOFF_MS, DaemonLocationCache, L2CacheEntry, L2FlightAcquire,
    acquire_or_wait_l2_flight, has_cached_capability_probe,
    invalidate_daemon_backoff_and_capability, is_daemon_in_failure_backoff, make_l2_key,
    next_l2_revision, persist_l2_cache, persist_l2_cache_with_revision, record_daemon_failure,
    snapshot_daemon_status, store_daemon_l1,
};
use axon_geolocation::{NativeLocationError, filter::LocationFilterRejection};

static TEST_SERIAL: Mutex<()> = Mutex::new(());

#[test]
fn ip_source_blocked_is_expected_while_real_location_failures_are_not() {
    assert!(is_expected_ip_source_filter(
        &NativeLocationError::Filtered(LocationFilterRejection::IpSourceBlocked.message())
    ));
    assert!(!is_expected_ip_source_filter(
        &NativeLocationError::Filtered(
            LocationFilterRejection::AccuracyTooLow {
                accuracy_meters: 5_000,
                limit_meters: 100,
            }
            .message()
        )
    ));
    assert!(!is_expected_ip_source_filter(&NativeLocationError::Timeout));
    assert!(!is_expected_ip_source_filter(
        &NativeLocationError::PermissionDenied
    ));
    assert!(!is_expected_ip_source_filter(
        &NativeLocationError::Unavailable("no provider".to_owned())
    ));
}

fn lock_test_serial() -> MutexGuard<'static, ()> {
    TEST_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn disabled_location_toggle_short_circuits_without_hardware_or_api_work() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    let config_path = temp.path().join("config.toml");
    let mut cfg = AxonConfig::default();
    cfg.location.enabled = false;
    ConfigLoader::save_to_path(&config_path, &cfg).expect("save config");

    let transport = json!({
        "clientLocation": {
            "latitude": 31.2397,
            "longitude": 121.4998,
            "accuracyMeters": 25.0,
            "source": "wifi",
            "capturedAtMs": now_unix_ms(),
            "cachedAddress": "上海市浦东新区世纪大道",
            "cachedProvider": "tencent",
            "clientKind": "desktop"
        }
    });

    let resolved =
        resolve_turn_locations(&runtime_root, &cfg, &config_path, Some(&transport), true);
    assert_eq!(resolved.client_location, None);
    assert_eq!(resolved.daemon_location, None);
}

#[test]
fn turn_resolution_reuses_client_cached_address_and_l2_offline_cache() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    let config_path = temp.path().join("config.toml");
    fs::create_dir_all(&runtime_root).expect("mkdir runtime");

    let env_key = "AXON_TEST_TENCENT_LOCATION_KEY_A";
    set_provider_credential(env_key, "dummy-test-key-value");
    let mut cfg = AxonConfig::default();
    cfg.location.enabled = true;
    cfg.location.provider = "tencent".to_owned();
    cfg.location.tencent_api_key_env = env_key.to_owned();
    ConfigLoader::save_to_path(&config_path, &cfg).expect("save config");

    let now = now_unix_ms();
    let mut entries = HashMap::new();
    entries.insert(
        make_l2_key(GeocodeProvider::Tencent, 31.2397, 121.4998),
        L2CacheEntry {
            address: "上海市浦东新区陆家嘴环路".to_owned(),
            provider: "tencent".to_owned(),
            resolved_at_ms: now,
        },
    );
    persist_l2_cache(&runtime_root, &entries);

    let hit = resolve_client_coords(
        &runtime_root,
        &config_path,
        31.2397,
        121.4998,
        Some(30.0),
        "wifi",
        false,
    )
    .expect("should hit persisted L2 cache without HTTP");
    assert!(hit.cached);
    assert_eq!(hit.address, "上海市浦东新区陆家嘴环路");

    let ip_rejected = resolve_client_coords(
        &runtime_root,
        &config_path,
        31.2397,
        121.4998,
        Some(20.0),
        "ip_address",
        false,
    )
    .expect_err("IP source must be rejected");
    assert!(ip_rejected.contains("IP"));

    let coarse_rejected = resolve_client_coords(
        &runtime_root,
        &config_path,
        31.2397,
        121.4998,
        Some(2000.0),
        "wifi",
        false,
    )
    .expect_err("coarse accuracy must be rejected");
    assert!(coarse_rejected.contains("误差半径"));

    let transport = json!({
        "clientLocation": {
            "latitude": 31.2397,
            "longitude": 121.4998,
            "accuracyMeters": 25.0,
            "source": "wifi",
            "capturedAtMs": now,
            "cachedAddress": "上海市浦东新区陆家嘴环路",
            "cachedProvider": "tencent",
            "clientKind": "desktop"
        }
    });
    let resolved =
        resolve_turn_locations(&runtime_root, &cfg, &config_path, Some(&transport), false);
    assert_eq!(
        resolved.client_location.as_deref(),
        Some("上海市浦东新区陆家嘴环路")
    );
}

#[test]
fn mobile_or_remote_client_location_never_overwrites_daemon_l1() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    let config_path = temp.path().join("config.toml");
    fs::create_dir_all(&runtime_root).expect("mkdir runtime");

    let env_key = "AXON_TEST_TENCENT_LOCATION_KEY_B";
    set_provider_credential(env_key, "dummy-test-key-value");
    let mut cfg = AxonConfig::default();
    cfg.location.enabled = true;
    cfg.location.provider = "tencent".to_owned();
    cfg.location.tencent_api_key_env = env_key.to_owned();
    ConfigLoader::save_to_path(&config_path, &cfg).expect("save config");

    let transport = json!({
        "clientLocation": {
            "latitude": 31.2244,
            "longitude": 121.4755,
            "accuracyMeters": 15.0,
            "source": "satellite",
            "capturedAtMs": now_unix_ms(),
            "cachedAddress": "上海市黄浦区南京西路",
            "cachedProvider": "tencent",
            "clientKind": "app"
        }
    });

    let resolved =
        resolve_turn_locations(&runtime_root, &cfg, &config_path, Some(&transport), false);
    assert_eq!(
        resolved.client_location.as_deref(),
        Some("上海市黄浦区南京西路")
    );
    assert_eq!(resolved.daemon_location, None);
    let (daemon_addr, _, _, _) = snapshot_daemon_status(&runtime_root, GeocodeProvider::Tencent);
    assert_eq!(daemon_addr, None);
}

#[test]
fn subagent_turn_uses_cache_only_without_live_capture() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    let config_path = temp.path().join("config.toml");
    fs::create_dir_all(&runtime_root).expect("mkdir runtime");

    let env_key = "AXON_TEST_TENCENT_LOCATION_KEY_C";
    set_provider_credential(env_key, "dummy-test-key-value");
    let mut cfg = AxonConfig::default();
    cfg.location.enabled = true;
    cfg.location.provider = "tencent".to_owned();
    cfg.location.tencent_api_key_env = env_key.to_owned();
    ConfigLoader::save_to_path(&config_path, &cfg).expect("save config");

    let now = now_unix_ms();
    let uncached = resolve_turn_locations(
        &runtime_root,
        &cfg,
        &config_path,
        Some(&json!({
            "clientLocation": {
                "latitude": 39.9042,
                "longitude": 116.4074,
                "accuracyMeters": 20.0,
                "source": "wifi",
                "capturedAtMs": now,
                "clientKind": "desktop"
            }
        })),
        false,
    );
    assert_eq!(uncached.client_location, None);
    assert_eq!(uncached.daemon_location, None);

    store_daemon_l1(
        &runtime_root,
        DaemonLocationCache {
            coords: GeoCoordinates {
                latitude: 39.9042,
                longitude: 116.4074,
                accuracy_meters: 20.0,
                source: GeoPositionSource::Wifi,
                captured_at_ms: now,
            },
            address: "北京市东城区东长安街".to_owned(),
            provider: "tencent".to_owned(),
            captured_at_ms: now,
            resolved_at_ms: now,
        },
    );
    let cached = resolve_turn_locations(&runtime_root, &cfg, &config_path, None, false);
    assert_eq!(
        cached.daemon_location.as_deref(),
        Some("北京市东城区东长安街")
    );
}

#[test]
fn daemon_failure_backoff_suppresses_repeated_attempts_until_invalidated() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    fs::create_dir_all(&runtime_root).expect("mkdir runtime");

    let now = now_unix_ms();
    record_daemon_failure(
        &runtime_root,
        "系统未授予位置权限".to_owned(),
        DAEMON_HARD_FAILURE_BACKOFF_MS,
        now,
    );
    assert!(is_daemon_in_failure_backoff(&runtime_root, now + 1_000));
    assert!(!is_daemon_in_failure_backoff(
        &runtime_root,
        now + DAEMON_HARD_FAILURE_BACKOFF_MS + 1
    ));

    invalidate_daemon_backoff_and_capability();
    assert!(!is_daemon_in_failure_backoff(&runtime_root, now + 1_000));
}

#[test]
fn disabled_location_status_returns_without_hardware_probe() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    let config_path = temp.path().join("config.toml");
    fs::create_dir_all(&runtime_root).expect("mkdir runtime");
    invalidate_daemon_backoff_and_capability();

    let mut cfg = AxonConfig::default();
    cfg.location.enabled = false;
    ConfigLoader::save_to_path(&config_path, &cfg).expect("save config");

    let status = location_status(&runtime_root, &config_path).expect("读取关闭态状态");
    assert!(!status.enabled);
    assert_eq!(status.daemon_status, "未开启");
    assert!(!has_cached_capability_probe(&runtime_root));
}

#[test]
fn missing_accuracy_on_non_satellite_source_is_rejected() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    let config_path = temp.path().join("config.toml");
    fs::create_dir_all(&runtime_root).expect("mkdir runtime");

    let env_key = "AXON_TEST_TENCENT_LOCATION_KEY_D";
    set_provider_credential(env_key, "dummy-test-key-value");
    let mut cfg = AxonConfig::default();
    cfg.location.enabled = true;
    cfg.location.provider = "tencent".to_owned();
    cfg.location.tencent_api_key_env = env_key.to_owned();
    ConfigLoader::save_to_path(&config_path, &cfg).expect("save config");

    let now = now_unix_ms();
    let mut entries = HashMap::new();
    entries.insert(
        make_l2_key(GeocodeProvider::Tencent, 31.2397, 121.4998),
        L2CacheEntry {
            address: "上海市浦东新区世纪大道".to_owned(),
            provider: "tencent".to_owned(),
            resolved_at_ms: now,
        },
    );
    persist_l2_cache(&runtime_root, &entries);

    let wifi_missing = json!({
        "clientLocation": {
            "latitude": 31.2397,
            "longitude": 121.4998,
            "source": "wifi",
            "capturedAtMs": now
        }
    });
    assert!(parse_client_sample(Some(&wifi_missing)).is_none());

    let sat_missing = json!({
        "clientLocation": {
            "latitude": 31.2397,
            "longitude": 121.4998,
            "source": "satellite",
            "capturedAtMs": now
        }
    });
    assert!(parse_client_sample(Some(&sat_missing)).is_some());

    let err = resolve_client_coords(
        &runtime_root,
        &config_path,
        31.2397,
        121.4998,
        None,
        "unknown",
        false,
    )
    .expect_err("未知来源缺少精度必须拒收");
    assert!(err.contains("缺少误差半径"));

    let ok = resolve_client_coords(
        &runtime_root,
        &config_path,
        31.2397,
        121.4998,
        None,
        "satellite",
        false,
    )
    .expect("卫星来源缺少精度应允许命中 L2");
    assert_eq!(ok.address, "上海市浦东新区世纪大道");
}

#[test]
fn background_resolve_short_circuits_when_disabled() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    let config_path = temp.path().join("config.toml");
    fs::create_dir_all(&runtime_root).expect("mkdir runtime");

    let mut cfg = AxonConfig::default();
    cfg.location.enabled = false;
    ConfigLoader::save_to_path(&config_path, &cfg).expect("save config");

    let err = resolve_client_coords(
        &runtime_root,
        &config_path,
        31.2397,
        121.4998,
        Some(25.0),
        "wifi",
        true,
    )
    .expect_err("总开关关闭时后台回填必须直接短路");
    assert!(err.contains("未开启"));
}

#[test]
fn l2_revision_skips_stale_snapshot_overwrite() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    fs::create_dir_all(&runtime_root).expect("mkdir runtime");

    let rev_old = next_l2_revision(&runtime_root);
    let rev_new = next_l2_revision(&runtime_root);
    assert!(rev_new > rev_old);

    let mut newer = HashMap::new();
    newer.insert(
        "k_new".to_owned(),
        L2CacheEntry {
            address: "新地址".to_owned(),
            provider: "tencent".to_owned(),
            resolved_at_ms: now_unix_ms(),
        },
    );
    assert!(persist_l2_cache_with_revision(
        &runtime_root,
        &newer,
        rev_new
    ));

    let mut older = HashMap::new();
    older.insert(
        "k_old".to_owned(),
        L2CacheEntry {
            address: "旧地址".to_owned(),
            provider: "tencent".to_owned(),
            resolved_at_ms: now_unix_ms(),
        },
    );
    assert!(!persist_l2_cache_with_revision(
        &runtime_root,
        &older,
        rev_old
    ));

    let raw = fs::read_to_string(runtime_root.join("location-cache.json")).expect("read cache");
    assert!(raw.contains("新地址"));
    assert!(!raw.contains("旧地址"));
}

#[test]
fn l2_single_flight_deduplicates_concurrent_same_key() {
    let _serial = lock_test_serial();
    let key = "tencent:3124:12150";
    let leader = match acquire_or_wait_l2_flight(key, Duration::from_secs(2)) {
        L2FlightAcquire::Leader(guard) => guard,
        L2FlightAcquire::Waited => panic!("首个请求必须成为 Leader"),
    };
    let handle = std::thread::spawn(move || {
        let outcome = acquire_or_wait_l2_flight(key, Duration::from_secs(2));
        matches!(outcome, L2FlightAcquire::Waited)
    });
    std::thread::sleep(Duration::from_millis(40));
    drop(leader);
    assert!(handle.join().expect("waiter thread"));
}

#[test]
fn local_loopback_desktop_reuses_coords_for_daemon_without_native_capture() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    let config_path = temp.path().join("config.toml");
    fs::create_dir_all(&runtime_root).expect("mkdir runtime");

    let env_key = "AXON_TEST_TENCENT_LOCATION_KEY_LOOPBACK";
    set_provider_credential(env_key, "dummy-test-key-value");
    let mut cfg = AxonConfig::default();
    cfg.location.enabled = true;
    cfg.location.provider = "tencent".to_owned();
    cfg.location.tencent_api_key_env = env_key.to_owned();
    ConfigLoader::save_to_path(&config_path, &cfg).expect("save config");

    let now = now_unix_ms();
    let transport = json!({
        "clientLocation": {
            "latitude": 31.2397,
            "longitude": 121.4998,
            "accuracyMeters": 18.0,
            "source": "wifi",
            "capturedAtMs": now,
            "cachedAddress": "上海市浦东新区陆家嘴环路1号",
            "cachedProvider": "tencent",
            "clientKind": "desktop",
            "localLoopback": true
        }
    });

    let resolved =
        resolve_turn_locations(&runtime_root, &cfg, &config_path, Some(&transport), true);
    assert_eq!(
        resolved.client_location.as_deref(),
        Some("上海市浦东新区陆家嘴环路1号")
    );
    assert_eq!(
        resolved.daemon_location.as_deref(),
        Some("上海市浦东新区陆家嘴环路1号")
    );
    let (daemon_addr, _, _, _) = snapshot_daemon_status(&runtime_root, GeocodeProvider::Tencent);
    assert_eq!(daemon_addr.as_deref(), Some("上海市浦东新区陆家嘴环路1号"));
}

#[test]
fn remote_desktop_without_loopback_does_not_overwrite_daemon_l1() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    let config_path = temp.path().join("config.toml");
    fs::create_dir_all(&runtime_root).expect("mkdir runtime");

    let env_key = "AXON_TEST_TENCENT_LOCATION_KEY_REMOTE_DESKTOP";
    set_provider_credential(env_key, "dummy-test-key-value");
    let mut cfg = AxonConfig::default();
    cfg.location.enabled = true;
    cfg.location.provider = "tencent".to_owned();
    cfg.location.tencent_api_key_env = env_key.to_owned();
    ConfigLoader::save_to_path(&config_path, &cfg).expect("save config");

    let transport = json!({
        "clientLocation": {
            "latitude": 31.2397,
            "longitude": 121.4998,
            "accuracyMeters": 18.0,
            "source": "wifi",
            "capturedAtMs": now_unix_ms(),
            "cachedAddress": "远端桌面街道地址",
            "cachedProvider": "tencent",
            "clientKind": "desktop"
        }
    });

    let resolved =
        resolve_turn_locations(&runtime_root, &cfg, &config_path, Some(&transport), false);
    assert_eq!(
        resolved.client_location.as_deref(),
        Some("远端桌面街道地址")
    );
    assert_eq!(resolved.daemon_location, None);
    let (daemon_addr, _, _, _) = snapshot_daemon_status(&runtime_root, GeocodeProvider::Tencent);
    assert_eq!(daemon_addr, None);
}

#[test]
fn provider_switch_reuses_fresh_daemon_coords_with_l2_cache() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    let config_path = temp.path().join("config.toml");
    fs::create_dir_all(&runtime_root).expect("mkdir runtime");

    let amap_key = "AXON_TEST_AMAP_SWITCH_KEY";
    set_provider_credential(amap_key, "dummy-amap-key");
    let mut cfg = AxonConfig::default();
    cfg.location.enabled = true;
    cfg.location.provider = "amap".to_owned();
    cfg.location.amap_api_key_env = amap_key.to_owned();
    ConfigLoader::save_to_path(&config_path, &cfg).expect("save config");

    let now = now_unix_ms();
    let mut entries = HashMap::new();
    entries.insert(
        make_l2_key(GeocodeProvider::Amap, 31.2397, 121.4998),
        L2CacheEntry {
            address: "上海市浦东新区高德街道".to_owned(),
            provider: "amap".to_owned(),
            resolved_at_ms: now,
        },
    );
    persist_l2_cache(&runtime_root, &entries);

    store_daemon_l1(
        &runtime_root,
        DaemonLocationCache {
            coords: GeoCoordinates {
                latitude: 31.2397,
                longitude: 121.4998,
                accuracy_meters: 20.0,
                source: GeoPositionSource::Wifi,
                captured_at_ms: now,
            },
            address: "腾讯旧地址".to_owned(),
            provider: "tencent".to_owned(),
            captured_at_ms: now,
            resolved_at_ms: now,
        },
    );

    let resolved = resolve_turn_locations(&runtime_root, &cfg, &config_path, None, false);
    assert_eq!(
        resolved.daemon_location.as_deref(),
        Some("上海市浦东新区高德街道")
    );
}

#[test]
fn missing_key_uses_env_fingerprint_without_reloading_unchanged_file() {
    use crate::location_cache::{record_env_file_loaded, should_reload_env_file};

    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let env_path = temp.path().join(".env");
    invalidate_daemon_backoff_and_capability();

    assert!(should_reload_env_file(&env_path, false));
    record_env_file_loaded(&env_path);
    assert!(!should_reload_env_file(&env_path, false));

    fs::write(&env_path, "TENCENT_MAP_API_KEY=abc\n").expect("write .env");
    assert!(should_reload_env_file(&env_path, false));
    record_env_file_loaded(&env_path);
    assert!(!should_reload_env_file(&env_path, false));
    assert!(should_reload_env_file(&env_path, true));
}

#[test]
fn location_status_tracks_tencent_secret_key_lifecycle_and_reloads_env() {
    let _serial = lock_test_serial();
    let temp = axon_test_support::test_temp_dir();
    let runtime_root = temp.path().join("runtime");
    let config_path = temp.path().join("config.toml");
    let env_path = temp.path().join(".env");
    fs::create_dir_all(&runtime_root).expect("mkdir runtime");
    invalidate_daemon_backoff_and_capability();

    let key_env = "AXON_TEST_LOC_STATUS_KEY";
    let sk_env = "AXON_TEST_LOC_STATUS_SK";
    let mut cfg = AxonConfig::default();
    cfg.location.enabled = true;
    cfg.location.provider = "tencent".to_owned();
    cfg.location.tencent_api_key_env = key_env.to_owned();
    cfg.location.tencent_secret_key_env = sk_env.to_owned();
    ConfigLoader::save_to_path(&config_path, &cfg).expect("save config");

    fs::write(&env_path, format!("{key_env}=key-val\n")).expect("write .env without sk");
    let initial = location_status(&runtime_root, &config_path).expect("status");
    assert!(initial.api_key_configured);
    assert_eq!(initial.secret_key_env, sk_env);
    assert!(!initial.secret_key_configured);

    fs::write(&env_path, format!("{key_env}=key-val\n{sk_env}=sk-val\n"))
        .expect("write .env with sk");
    let with_sk = location_status(&runtime_root, &config_path).expect("status with sk");
    assert!(with_sk.secret_key_configured);

    fs::write(&env_path, format!("{key_env}=key-val\n")).expect("clear sk from .env");
    let cleared = location_status(&runtime_root, &config_path).expect("status after clear");
    assert!(!cleared.secret_key_configured);

    cfg.location.tencent_secret_key_env.clear();
    ConfigLoader::save_to_path(&config_path, &cfg).expect("save empty sk env");
    let unsigned = location_status(&runtime_root, &config_path).expect("unsigned status");
    assert_eq!(unsigned.secret_key_env, "");
    assert!(!unsigned.secret_key_configured);
}
