//! 一次性配对存储与 QR URI 编码测试。

use super::*;
use crate::infrastructure::gateway_auth::GatewayKeyStore;

#[test]
fn pairing_create_and_redeem_is_strictly_one_time_and_hides_plaintext_on_disk() {
    let dir = axon_test_support::test_temp_path("gateway-pairing-one-time");
    let key_store = GatewayKeyStore::open(&dir).expect("打开 Key 存储");
    let pairing_store = GatewayPairingStore::open(&dir).expect("打开配对存储");

    let session = pairing_store
        .create(Some(300), Some("my-phone"))
        .expect("应成功生成一次性配对码");
    assert!(session.pair_token.starts_with(PLAINTEXT_PAIR_PREFIX));

    // 落盘文件只允许存盐与摘要，绝不能出现配对明文。
    let disk_text =
        std::fs::read_to_string(dir.join(DEFAULT_PAIRING_STORE_RELATIVE_PATH)).expect("读盘");
    assert!(!disk_text.contains(&session.pair_token));

    // 从同目录新开一份存储句柄也能立即核销（CLI 与 Daemon 热共享）。
    let reader_handle = GatewayPairingStore::open(&dir).expect("新句柄打开");
    let issued = reader_handle
        .redeem(
            &session.pair_token,
            &key_store,
            PairingDevice {
                name: Some("iPhone 16 Pro"),
                tag: Some("客厅平板"),
                model: Some("iPhone17,1"),
            },
            None,
            Some("192.168.1.25"),
        )
        .expect("首次兑换必须成功");
    assert_eq!(issued.label, "iPhone 16 Pro");
    assert!(key_store.verify(&issued.plaintext).is_some());
    // 设备标签与型号随 Key 落进列表摘要。
    let listed = key_store.list();
    assert_eq!(listed[0].device_tag.as_deref(), Some("客厅平板"));
    assert_eq!(listed[0].device_model.as_deref(), Some("iPhone17,1"));

    // 同一配对码第二次兑换或从原句柄重放必须立即拒绝。
    assert_eq!(
        pairing_store
            .redeem(
                &session.pair_token,
                &key_store,
                PairingDevice::default(),
                None,
                None,
            )
            .err(),
        Some(GatewayPairingError::InvalidOrExpired)
    );
}

#[test]
fn preset_label_fallback_does_not_fabricate_device_tag() {
    let dir = axon_test_support::test_temp_path("gateway-pairing-preset-label");
    let key_store = GatewayKeyStore::open(&dir).expect("打开 Key 存储");
    let pairing_store = GatewayPairingStore::open(&dir).expect("打开配对存储");

    let session = pairing_store
        .create(Some(300), Some("预设用途标签"))
        .expect("生成配对码");
    // 客户端未上报 deviceName：Key 标签回落预设标签，但设备标签必须留空。
    let issued = pairing_store
        .redeem(
            &session.pair_token,
            &key_store,
            PairingDevice {
                name: None,
                tag: None,
                model: Some("Pixel 9"),
            },
            None,
            None,
        )
        .expect("兑换");
    assert_eq!(issued.label, "预设用途标签");

    let listed = key_store.list();
    assert_eq!(listed[0].label, "预设用途标签");
    assert_eq!(
        listed[0].device_tag, None,
        "未上报设备名时不得拿预设标签冒充设备标签"
    );
    assert_eq!(listed[0].device_model.as_deref(), Some("Pixel 9"));
}

#[test]
fn device_tag_is_independent_from_device_name() {
    let dir = axon_test_support::test_temp_path("gateway-pairing-device-tag");
    let key_store = GatewayKeyStore::open(&dir).expect("打开 Key 存储");
    let pairing_store = GatewayPairingStore::open(&dir).expect("打开配对存储");

    // 只上报 deviceName：Key 标签跟设备名走，但设备标签必须保持未上报。
    let name_only = pairing_store
        .create(Some(300), Some("预设标签"))
        .expect("生成配对码");
    let issued = pairing_store
        .redeem(
            &name_only.pair_token,
            &key_store,
            PairingDevice {
                name: Some("小明的手机"),
                tag: None,
                model: None,
            },
            None,
            None,
        )
        .expect("兑换");
    assert_eq!(issued.label, "小明的手机");
    let listed = key_store.list();
    let record = listed
        .iter()
        .find(|key| key.id == issued.id)
        .expect("列表含本次 Key");
    assert_eq!(record.device_tag, None, "设备名不得冒充设备标签");

    // 只上报 deviceTag：Key 标签回落预设标签，设备标签独立落盘。
    let tag_only = pairing_store
        .create(Some(300), Some("书房用途标签"))
        .expect("生成配对码");
    let tagged = pairing_store
        .redeem(
            &tag_only.pair_token,
            &key_store,
            PairingDevice {
                name: None,
                tag: Some("  书房平板  "),
                model: None,
            },
            None,
            None,
        )
        .expect("兑换");
    assert_eq!(tagged.label, "书房用途标签");
    let listed = key_store.list();
    let record = listed
        .iter()
        .find(|key| key.id == tagged.id)
        .expect("列表含本次 Key");
    assert_eq!(record.device_tag.as_deref(), Some("书房平板"));
}

#[test]
fn expired_or_forged_pairing_token_is_rejected() {
    let dir = axon_test_support::test_temp_path("gateway-pairing-expiry");
    let key_store = GatewayKeyStore::open(&dir).expect("打开 Key 存储");
    let pairing_store = GatewayPairingStore::open(&dir).expect("打开配对存储");

    let session = pairing_store
        .create(Some(60), None)
        .expect("应成功生成配对码");
    assert_eq!(
        pairing_store
            .redeem_at(
                &session.pair_token,
                &key_store,
                PairingDevice::default(),
                None,
                None,
                session.expires_at_ms + 1,
            )
            .err(),
        Some(GatewayPairingError::InvalidOrExpired)
    );
    assert_eq!(
        pairing_store
            .redeem(
                "axon_pair_forged_secret",
                &key_store,
                PairingDevice::default(),
                None,
                None,
            )
            .err(),
        Some(GatewayPairingError::InvalidOrExpired)
    );
}

#[test]
fn qr_uri_encodes_version_endpoints_and_token() {
    let endpoints = vec![
        "http://192.168.1.10:3143".to_owned(),
        "https://axon.example.com".to_owned(),
    ];
    let uri = encode_pairing_qr_uri(Some("Mac Studio"), &endpoints, "axon_pair_abc_xyz", 123456)
        .expect("生成二维码载荷");
    let encoded = uri
        .strip_prefix(PAIRING_URI_PREFIX)
        .expect("必须带标准 URI 前缀");
    let bytes = base64_decode(encoded).expect("payload 必须是合法 base64url");
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("payload 必须是 JSON");
    assert_eq!(json["v"], 1);
    assert_eq!(json["name"], "Mac Studio");
    assert_eq!(json["pairToken"], "axon_pair_abc_xyz");
    assert_eq!(json["expiresAtMs"], 123456);
    assert_eq!(json["endpoints"][0], "http://192.168.1.10:3143");
}

#[test]
fn lan_ipv4_filter_skips_clash_tun_and_link_local() {
    assert!(!is_usable_lan_ipv4(Ipv4Addr::new(198, 18, 0, 1)));
    assert!(!is_usable_lan_ipv4(Ipv4Addr::new(198, 19, 255, 254)));
    assert!(!is_usable_lan_ipv4(Ipv4Addr::new(169, 254, 12, 34)));
    assert!(!is_usable_lan_ipv4(Ipv4Addr::LOCALHOST));
    assert!(is_usable_lan_ipv4(Ipv4Addr::new(192, 168, 1, 10)));
    assert!(is_usable_lan_ipv4(Ipv4Addr::new(10, 0, 0, 5)));

    let picked = pick_preferred_lan_ipv4(&[
        Ipv4Addr::new(198, 18, 0, 1),
        Ipv4Addr::new(172, 20, 96, 1),
        Ipv4Addr::new(192, 168, 40, 76),
    ]);
    assert_eq!(picked, Some(Ipv4Addr::new(192, 168, 40, 76)));
}

#[test]
fn redeem_with_same_request_id_replays_same_key_without_orphan() {
    let dir = axon_test_support::test_temp_path("gateway-pairing-idempotent");
    let key_store = GatewayKeyStore::open(&dir).expect("打开 Key 存储");
    let pairing_store = GatewayPairingStore::open(&dir).expect("打开配对存储");
    let session = pairing_store
        .create(Some(300), Some("幂等测试"))
        .expect("生成配对码");

    let first = pairing_store
        .redeem_with_request_id(
            &session.pair_token,
            &key_store,
            PairingDevice {
                name: Some("iPhone 16"),
                tag: None,
                model: None,
            },
            None,
            None,
            Some("req-1"),
        )
        .expect("首次兑换");
    // 响应丢失后的同一 requestId 重试：回放同一把 Key 与同一明文，不再新签发。
    let replay = pairing_store
        .redeem_with_request_id(
            &session.pair_token,
            &key_store,
            PairingDevice::default(),
            None,
            None,
            Some("req-1"),
        )
        .expect("同 requestId 重试应回放");
    assert_eq!(replay.id, first.id);
    assert_eq!(replay.plaintext, first.plaintext);
    assert_eq!(replay.label, first.label);
    assert_eq!(key_store.list().len(), 1, "重试不得产生孤儿 Key");

    // 不同 requestId 的重放仍按已用拒绝；旧客户端不带 requestId 同样保持一次性。
    assert_eq!(
        pairing_store
            .redeem_with_request_id(
                &session.pair_token,
                &key_store,
                PairingDevice::default(),
                None,
                None,
                Some("req-2"),
            )
            .err(),
        Some(GatewayPairingError::InvalidOrExpired)
    );
    assert_eq!(
        pairing_store
            .redeem(
                &session.pair_token,
                &key_store,
                PairingDevice::default(),
                None,
                None,
            )
            .err(),
        Some(GatewayPairingError::InvalidOrExpired)
    );
}

#[test]
fn redeem_replay_stops_at_pairing_expiry_and_wipes_plaintext() {
    let dir = axon_test_support::test_temp_path("gateway-pairing-replay-ttl");
    let key_store = GatewayKeyStore::open(&dir).expect("打开 Key 存储");
    let pairing_store = GatewayPairingStore::open(&dir).expect("打开配对存储");
    let session = pairing_store
        .create(Some(60), Some("ttl"))
        .expect("生成配对码");

    let first = pairing_store
        .redeem_at_with_request_id(
            &session.pair_token,
            &key_store,
            PairingDevice::default(),
            None,
            None,
            Some("req-ttl"),
            session.expires_at_ms.saturating_sub(1),
        )
        .expect("有效期内兑换");

    // 配对码过期后，同一 requestId 也不能再回放；过期请求顺手把盘上明文抹掉。
    assert_eq!(
        pairing_store
            .redeem_at_with_request_id(
                &session.pair_token,
                &key_store,
                PairingDevice::default(),
                None,
                None,
                Some("req-ttl"),
                session.expires_at_ms,
            )
            .err(),
        Some(GatewayPairingError::InvalidOrExpired)
    );
    let disk =
        std::fs::read_to_string(dir.join(DEFAULT_PAIRING_STORE_RELATIVE_PATH)).expect("读配对存储");
    assert!(!disk.contains(&first.plaintext), "过期后明文必须从盘上抹除");
}
