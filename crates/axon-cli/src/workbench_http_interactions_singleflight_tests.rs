//! Singleflight 跟随者等待上限的回归用例。
//!
//! 为什么单独成文件：缓存主体已接近 700 行硬限，合流语义的单测放这里，主文件只留一行模块声明。

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::*;

/// 唯一的合流键：不同用例之间不能互相命中在途槽位。
fn unique_key(root: &str) -> SingleflightKey {
    SingleflightKey::Unindexed {
        root: PathBuf::from(root),
        session_id: "session-singleflight-timeout".to_owned(),
        limit: 1,
        brief: false,
        include_latest_tail: false,
    }
}

#[test]
fn follower_builds_by_itself_when_the_leader_exceeds_the_wait_window() {
    let key = unique_key("/root-singleflight-timeout");
    let leader_key = key.clone();
    let (started_tx, started_rx) = mpsc::channel();
    let leader = std::thread::spawn(move || {
        run_singleflight_with_timeout(leader_key, Duration::from_secs(30), move || {
            // 走到这里说明槽位已经由领导者占住，跟随者随后一定能看到它。
            let _ = started_tx.send(());
            std::thread::sleep(Duration::from_millis(300));
            Ok(Arc::new(b"leader".to_vec()))
        })
    });
    started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("领导者应已进入构建");

    let started = Instant::now();
    let outcome = run_singleflight_with_timeout(key, Duration::from_millis(10), || {
        Ok(Arc::new(b"follower".to_vec()))
    })
    .expect("跟随者自行构建应成功");
    assert_eq!(&outcome[..], b"follower");
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "跟随者不应等满领导者，实际 {:?}",
        started.elapsed()
    );

    let leader_bytes = leader
        .join()
        .expect("领导者线程正常结束")
        .expect("领导者构建成功");
    assert_eq!(
        &leader_bytes[..],
        b"leader",
        "领导者结果不得被跟随者的构建替换"
    );
}
