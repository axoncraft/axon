use super::*;

fn test_root(tag: &str) -> PathBuf {
    axon_test_support::test_temp_root()
        .join(format!("axon-content-archive-{tag}-{}", std::process::id()))
}

#[test]
fn archives_full_output_and_reads_it_by_ref() {
    let root = test_root("roundtrip");
    let runtime = ContentArchiveRuntime::new(4);

    let reference = runtime
        .archive_text(&root, "stdout", "abcdef", "verify-1")
        .expect("输出归档应成功");

    assert!(reference.truncated);
    assert_eq!(reference.preview, "abcd");
    let output_ref = reference.output_ref.expect("截断输出应有归档引用");
    assert_eq!(runtime.read_output(&root, &output_ref).unwrap(), b"abcdef");
    let _ = fs::remove_dir_all(root);
}

/// P3 回归：对**相同内容**重复归档必须复用同一对象，且不残留临时文件。
///
/// 判重顺序调整后，「内容已归档」会在创建临时文件**之前**直接返回：
/// 本用例守住该新分支不泄漏临时文件，并确认同一内容始终映射到同一归档对象。
#[test]
fn rearchiving_identical_content_reuses_the_object_without_temp_residue() {
    let root = test_root("dedup-reuse");
    fs::create_dir_all(&root).unwrap();
    let source_path = root.join("session.shell.log");
    fs::write(&source_path, b"repeated archive payload").unwrap();
    let runtime = ContentArchiveRuntime::default();

    let first = runtime
        .archive_file(
            &root,
            &source_path,
            "tool://builtin/shell_command",
            "preview",
        )
        .expect("首次归档应成功");
    let second = runtime
        .archive_file(
            &root,
            &source_path,
            "tool://builtin/shell_command",
            "preview",
        )
        .expect("重复归档应成功");

    assert_eq!(first.sha256, second.sha256, "相同内容必然产生相同内容哈希");
    assert_eq!(
        first.archive_ref, second.archive_ref,
        "相同内容必须复用同一归档对象"
    );
    let directory = root.join(CONTENT_ARCHIVE_DIR_NAME);
    let entries = fs::read_dir(&directory).unwrap().count();
    assert_eq!(
        entries, 1,
        "判重命中路径不得残留临时文件，归档目录实际有 {entries} 个条目"
    );
    let _ = fs::remove_dir_all(root);
}

/// R2 审计 N-F-08 回归：源在两次归档之间**追加**后，新归档必须产生与实际内容
/// 一致的新对象：即「长度未变复用 probe 哈希、长度增长重哈希临时文件」的
/// 条件哈希分支在增长场景下不得产出「文件名与内容不符」的归档。
#[test]
fn appending_to_source_produces_a_new_archive_matching_actual_content() {
    let root = test_root("append-growth");
    fs::create_dir_all(&root).unwrap();
    let source_path = root.join("session.shell.log");
    fs::write(&source_path, b"first chunk").unwrap();
    let runtime = ContentArchiveRuntime::default();

    let first = runtime
        .archive_file(
            &root,
            &source_path,
            "tool://builtin/shell_command",
            "preview",
        )
        .expect("首次归档应成功");

    // 模拟 shell reader 线程继续向 tee 归档追加。
    let mut appended = fs::read(&source_path).unwrap();
    appended.extend_from_slice(b" + appended tail");
    fs::write(&source_path, &appended).unwrap();

    let second = runtime
        .archive_file(
            &root,
            &source_path,
            "tool://builtin/shell_command",
            "preview",
        )
        .expect("追加后归档应成功");

    assert_ne!(first.sha256, second.sha256, "内容增长必须产生新内容哈希");
    assert_ne!(
        first.archive_ref, second.archive_ref,
        "内容增长必须落位为新的归档对象"
    );
    assert_eq!(
        ContentArchiveRuntime::default()
            .read_output(&root, &second)
            .unwrap(),
        appended,
        "新归档对象必须与实际追加后的内容逐字节一致"
    );
    let _ = fs::remove_dir_all(root);
}

/// R2 审计 N-A-04 回归：临时文件序号在进程内严格单调，连续取用不得碰撞。
#[test]
fn unique_suffix_is_strictly_monotonic_within_the_process() {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..1_000 {
        assert!(seen.insert(unique_suffix()), "临时文件后缀发生进程内碰撞");
    }
}

#[test]
fn archive_file_streams_output_larger_than_copy_buffer() {
    let root = test_root("streaming-file");
    fs::create_dir_all(&root).unwrap();
    let source_path = root.join("shell-full-output.log");
    let expected = vec![b'x'; CONTENT_ARCHIVE_COPY_BUFFER_BYTES + 1];
    fs::write(&source_path, &expected).unwrap();

    let output_ref = ContentArchiveRuntime::default()
        .archive_file(
            &root,
            &source_path,
            "tool://builtin/shell_command",
            "preview",
        )
        .expect("流式归档应成功");

    assert_eq!(output_ref.byte_len, expected.len());
    assert_eq!(
        ContentArchiveRuntime::default()
            .read_output(&root, &output_ref)
            .unwrap(),
        expected
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn rejects_tampered_archive_and_path_escape() {
    let root = test_root("tamper");
    let runtime = ContentArchiveRuntime::new(4);
    let reference = runtime
        .archive_text(&root, "stdout", "abcdef", "verify-2")
        .unwrap()
        .output_ref
        .unwrap();
    let path = root.join(&reference.archive_ref.as_ref().unwrap().relative_path);
    fs::write(path, "tampered").unwrap();
    assert!(runtime.read_output(&root, &reference).is_err());

    let escaped = OutputRef {
        archive_ref: Some(OutputArchiveReference {
            relative_path: "../outside.log".to_owned(),
        }),
        ..reference
    };
    assert!(runtime.read_output(&root, &escaped).is_err());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn shadow_archive_persists_and_dedupes_without_sync() {
    let root = test_root("shadow");
    let runtime = ContentArchiveRuntime::default();
    let first = runtime
        .archive_text_shadow(&root, "result", "shadow payload", "verify-shadow")
        .unwrap()
        .output_ref
        .unwrap();
    let second = runtime
        .archive_text_shadow(&root, "result", "shadow payload", "verify-shadow")
        .unwrap()
        .output_ref
        .unwrap();
    assert_eq!(first.sha256, second.sha256);
    assert_eq!(
        runtime.read_output(&root, &first).unwrap(),
        b"shadow payload"
    );
    let _ = fs::remove_dir_all(root);
}
