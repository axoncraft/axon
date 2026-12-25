use super::*;

#[test]
fn alias_paths_share_single_library_runtime() {
    let temp = axon_test_support::test_temp_dir();
    let axon_root = temp.path().join("root");
    let library_root = axon_root.join(crate::scope::AXON_HOME_WORKSPACE_LIBRARY_DIR_NAME);
    std::fs::create_dir_all(&library_root).expect("创建测试库目录");
    let hub = MemoryHub::for_axon_root(
        axon_root,
        false,
        crate::MEMORY_CONFIG_DEFAULT_EMBEDDING_DIMENSION,
    );
    let direct = hub
        .get_or_open_lib(library_root.clone(), false)
        .expect("直接路径打开库");
    let alias = library_root.join("cards").join("..");
    let aliased = hub.get_or_open_lib(alias, false).expect("别名路径打开库");
    assert!(
        Arc::ptr_eq(&direct, &aliased),
        "同一物理库的别名路径必须复用同一 LibraryRuntime 实例"
    );
    let registry = hub.registry.read().expect("registry 锁不应中毒");
    assert_eq!(registry.libs.len(), 1, "注册表不应出现同库重复实例");
}

#[test]
fn normalize_library_root_stays_stable_for_missing_tail() {
    let temp = axon_test_support::test_temp_dir();
    let anchor = temp.path().join("anchor");
    std::fs::create_dir_all(&anchor).expect("创建锚点目录");
    let alias = anchor.join("..").join("pending").join("workspace-memory");
    let before = crate::library_card_ops::normalize_library_root(&alias);
    std::fs::create_dir_all(temp.path().join("pending").join("workspace-memory"))
        .expect("创建目标目录");
    let after = crate::library_card_ops::normalize_library_root(&alias);
    assert_eq!(before, after, "目录创建前后归一化路径必须一致");
    assert!(
        !before.to_string_lossy().contains(".."),
        "缺失尾部也必须完成规范化: {}",
        before.display()
    );
}
