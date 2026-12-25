use std::path::PathBuf;

/// 创建临时测试根目录
pub fn test_root(test_name: &str) -> PathBuf {
    axon_test_support::test_temp_root().join(format!(
        "axon-cli-test-{test_name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ))
}