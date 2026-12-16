//! `axon upgrade --apply` 的不可变 release 发布实现。

use std::{
    collections::BTreeSet,
    env,
    fs::{self, File},
    io::Read as _,
    path::{Path, PathBuf},
};

use axon_crypto::Sha256Hex;
use axon_fs_walk::{EntryKind, Walk, WalkAction, WalkOpts};
use axon_process::non_interactive_command;
use serde::{Deserialize, Serialize};

use super::UpgradeApplyReport;

const VERSIONS_DIR: &str = "versions";
const CURRENT_MANIFEST: &str = "current.json";
const PREVIOUS_MANIFEST: &str = "previous.json";
const INSTALL_LOCK: &str = "install.lock";
const STATE_DIR: &str = "state";
const RUNTIME_RELEASE_LEASES_DIR: &str = "runtime-release-leases";

#[derive(Debug, Deserialize, Serialize)]
struct CurrentManifest {
    #[serde(rename = "versionId")]
    version_id: String,
}

pub(super) fn apply_upgrade(
    archive_path: &str,
    expected_sha256: &str,
    version: &str,
    target: &str,
) -> Result<UpgradeApplyReport, String> {
    let archive = Path::new(archive_path);
    if !archive.is_file() {
        return Err(format!("下载的 archive 不存在: {}", archive.display()));
    }
    verify_archive_sha256(archive, expected_sha256)?;
    let install_root = managed_install_root()?;
    let _lock = acquire_install_lock(&install_root)?;
    let release_name = release_name(version, target)?;
    let release_dir = install_root.join(VERSIONS_DIR).join(&release_name);

    if release_dir.exists() && release_binary(&release_dir).is_err() {
        fs::remove_dir_all(&release_dir)
            .map_err(|error| format!("清理残缺 release 目录失败: {error}"))?;
    }
    if !release_dir.exists() {
        publish_release(archive, &install_root, &release_name, &release_dir)?;
    }
    let release_bin = release_binary(&release_dir)?;
    if !smoke_test(&release_bin) {
        return Err(format!(
            "release 无法通过 axon --version 验证: {}",
            release_bin.display()
        ));
    }

    let previous = active_release(&install_root).ok();
    activate_release(&install_root, &release_dir, previous.as_deref())?;
    if let Err(error) = restart_daemon_after_upgrade(&install_root) {
        if let Some(prev) = previous.as_deref()
            && let Some(prev_id) = prev.file_name().and_then(|name| name.to_str())
        {
            let _ = write_manifest(&install_root, CURRENT_MANIFEST, prev_id);
        }
        return Err(error);
    }
    warn_if_release_gc_fails(&install_root);
    Ok(UpgradeApplyReport {
        backup_path: previous
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_default(),
        install_path: install_root
            .join(CURRENT_MANIFEST)
            .to_string_lossy()
            .to_string(),
        rolled_back: false,
    })
}

pub(super) fn rollback_upgrade() -> Result<UpgradeApplyReport, String> {
    let install_root = managed_install_root()?;
    let _lock = acquire_install_lock(&install_root)?;
    let previous = active_manifest_release(&install_root, PREVIOUS_MANIFEST)?;
    let current = active_release(&install_root)?;
    activate_release(&install_root, &previous, Some(&current))?;
    if let Err(error) = restart_daemon_after_upgrade(&install_root) {
        if let Some(cur_id) = current.file_name().and_then(|name| name.to_str()) {
            let _ = write_manifest(&install_root, CURRENT_MANIFEST, cur_id);
        }
        return Err(error);
    }
    warn_if_release_gc_fails(&install_root);
    Ok(UpgradeApplyReport {
        backup_path: current.to_string_lossy().to_string(),
        install_path: install_root
            .join(CURRENT_MANIFEST)
            .to_string_lossy()
            .to_string(),
        rolled_back: true,
    })
}

pub(crate) fn cleanup_releases_after_startup() {
    if let Ok(root) = managed_install_root()
        && let Ok(_lock) = acquire_install_lock(&root)
    {
        warn_if_release_gc_fails(&root);
    }
}

fn verify_archive_sha256(archive: &Path, expected_sha256: &str) -> Result<(), String> {
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("缺少有效的 archive SHA-256 校验值，已拒绝升级".to_owned());
    }
    let mut file =
        File::open(archive).map_err(|error| format!("读取 archive 用于校验失败: {error}"))?;
    let mut hasher = Sha256Hex::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buf)
            .map_err(|error| format!("读取 archive 字节失败: {error}"))?;
        if count == 0 {
            break;
        }
        hasher.update(&buf[..count]);
    }
    let actual = hasher.finalize_hex();
    if actual != expected {
        return Err(format!(
            "archive SHA-256 校验失败: 期望 {expected}, 实际 {actual}"
        ));
    }
    Ok(())
}

fn managed_install_root() -> Result<PathBuf, String> {
    let current = env::current_exe().map_err(|error| format!("解析当前 axon 路径失败: {error}"))?;
    let resolved = fs::canonicalize(&current)
        .map_err(|error| format!("解析当前 axon 实际路径失败: {error}"))?;
    let release_dir = resolved
        .parent()
        .ok_or_else(|| "当前 axon 路径缺少 release 目录".to_owned())?;
    let releases_dir = release_dir
        .parent()
        .ok_or_else(|| "当前 axon 路径不属于受管 release".to_owned())?;
    if releases_dir.file_name().and_then(|name| name.to_str()) != Some(VERSIONS_DIR) {
        return Err("当前 Axon 不位于受管 versions 目录，无法执行自升级".to_owned());
    }
    releases_dir
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "当前 Axon 安装根目录无效".to_owned())
}

fn acquire_install_lock(root: &Path) -> Result<File, String> {
    fs::create_dir_all(root).map_err(|error| format!("创建安装根目录失败: {error}"))?;
    let lock_path = root.join(INSTALL_LOCK);
    let lock = File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| format!("打开安装锁失败: {error}"))?;
    lock.try_lock()
        .map_err(|_| "已有 Axon 安装、升级或回滚操作正在执行".to_owned())?;
    Ok(lock)
}

fn release_name(version: &str, _target: &str) -> Result<String, String> {
    let valid = |value: &str| {
        !value.is_empty()
            && value != "."
            && value != ".."
            && !value.starts_with('.')
            && !value.ends_with('.')
            && value
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    };
    if !valid(version) {
        return Err("release 版本包含不安全字符".to_owned());
    }
    Ok(version.to_owned())
}

fn publish_release(
    archive: &Path,
    install_root: &Path,
    release_name: &str,
    release_dir: &Path,
) -> Result<(), String> {
    let releases_dir = install_root.join(VERSIONS_DIR);
    fs::create_dir_all(&releases_dir).map_err(|error| format!("创建 release 目录失败: {error}"))?;
    let staging = releases_dir.join(format!(".staging.{release_name}.{}", std::process::id()));
    if staging.exists() {
        fs::remove_dir_all(&staging)
            .map_err(|error| format!("清理旧 staging 目录失败: {error}"))?;
    }
    fs::create_dir_all(&staging).map_err(|error| format!("创建 staging 目录失败: {error}"))?;
    let extract_dir = staging.join("extract");
    if let Err(error) =
        super::upgrade_archive::extract_archive(archive, &extract_dir).and_then(|_| {
            let binary = find_binary_in_dir(&extract_dir)?;
            let package_root = binary
                .parent()
                .ok_or_else(|| "release 二进制缺少父目录".to_owned())?;
            fs::rename(package_root, release_dir).or_else(|move_error| {
                // Windows 上把目录改名进受管 versions 目录，可能被仍持有句柄的旧进程、
                // 实时扫描或索引服务挡住（表现为 os error 5 拒绝访问），也可能跨卷。
                // 退回逐文件复制：落地结果一致，且失败时能指到具体目录，
                // 不用让用户去猜是哪一层被占用。
                copy_dir_recursive(package_root, release_dir).map_err(|copy_error| {
                    format!("发布 release 失败: 改名失败({move_error})，复制失败({copy_error})")
                })
            })
        })
    {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    let _ = fs::remove_dir_all(&staging);
    Ok(())
}

fn find_binary_in_dir(dir: &Path) -> Result<PathBuf, String> {
    #[cfg(windows)]
    let binary_name = "axon.exe";
    #[cfg(not(windows))]
    let binary_name = "axon";
    let mut found = None;
    Walk::run(dir, &WalkOpts::default(), |entry| {
        if entry.kind == EntryKind::File
            && entry.path.file_name().and_then(|name| name.to_str()) == Some(binary_name)
        {
            found = Some(entry.path.clone());
            return WalkAction::Stop;
        }
        WalkAction::Continue
    })
    .map_err(|_| format!("解压后未找到 {binary_name}"))?;
    found.ok_or_else(|| format!("解压后未找到 {binary_name}"))
}

/// 递归复制目录树。`fs::rename` 在 Windows 上跨卷或目标被持有时会失败，
/// 这里作为发布 release 的兜底路径：只做复制，不做删除以外的判断。
fn copy_dir_recursive(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let destination = target.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &destination)?;
        } else {
            fs::copy(entry.path(), &destination)?;
        }
    }
    Ok(())
}

fn release_binary(release: &Path) -> Result<PathBuf, String> {
    let name = if cfg!(windows) { "axon.exe" } else { "axon" };
    let binary = release.join(name);
    binary
        .is_file()
        .then_some(binary)
        .ok_or_else(|| format!("release 缺少 {name}: {}", release.display()))
}

fn active_release(root: &Path) -> Result<PathBuf, String> {
    active_manifest_release(root, CURRENT_MANIFEST)
}

fn active_manifest_release(root: &Path, name: &str) -> Result<PathBuf, String> {
    let manifest: CurrentManifest = serde_json::from_slice(
        &fs::read(root.join(name)).map_err(|error| format!("读取 {name} 失败: {error}"))?,
    )
    .map_err(|error| format!("解析 {name} 失败: {error}"))?;
    if manifest.version_id.is_empty()
        || manifest.version_id.contains(['/', '\\'])
        || manifest.version_id.contains("..")
    {
        return Err(format!("{name} versionId 无效"));
    }
    let versions = root.join(VERSIONS_DIR);
    let release = versions.join(manifest.version_id);
    validate_managed_release_path(&release, &versions, name)?;
    release
        .is_dir()
        .then_some(release)
        .ok_or_else(|| format!("{name} 指向的版本不存在"))
}

fn activate_release(root: &Path, release: &Path, previous: Option<&Path>) -> Result<(), String> {
    let version_id = release
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && !name.contains(['/', '\\']))
        .ok_or_else(|| "版本目录名称无效".to_owned())?;
    if let Some(previous) = previous {
        let previous_id = previous
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "回滚版本目录名称无效".to_owned())?;
        write_manifest(root, PREVIOUS_MANIFEST, previous_id)?;
    }
    write_manifest(root, CURRENT_MANIFEST, version_id)
}

fn write_manifest(root: &Path, name: &str, version_id: &str) -> Result<(), String> {
    let manifest = serde_json::to_vec(&CurrentManifest {
        version_id: version_id.to_owned(),
    })
    .map_err(|error| format!("序列化 {name} 失败: {error}"))?;
    let temporary = root.join(format!(".{name}.{}.tmp", std::process::id()));
    fs::write(&temporary, manifest).map_err(|error| format!("写入 {name} 失败: {error}"))?;
    fs::rename(&temporary, root.join(name)).map_err(|error| format!("切换 {name} 失败: {error}"))
}

fn warn_if_release_gc_fails(root: &Path) {
    if let Err(error) = garbage_collect_releases(root) {
        axon_logger::warning(&format!("Axon release 回收已跳过: {error}"));
    }
}

fn restart_daemon_after_upgrade(root: &Path) -> Result<(), String> {
    let launcher = root.join("launcher").join(if cfg!(windows) {
        "axon-launcher.exe"
    } else {
        "axon-launcher"
    });
    if !launcher.is_file() {
        return Ok(());
    }
    let status = non_interactive_command(&launcher)
        .args(["daemon", "status"])
        .output()
        .map_err(|error| format!("读取升级前 Daemon 状态失败: {error}"))?;
    let report: serde_json::Value = match serde_json::from_slice(&status.stdout) {
        Ok(value) => value,
        Err(error) => {
            if !status.status.success() {
                return Err("读取升级前 Daemon 状态失败".to_owned());
            }
            return Err(format!("解析升级前 Daemon 状态失败: {error}"));
        }
    };
    if report.get("installed") != Some(&serde_json::Value::Bool(true)) {
        return Ok(());
    }
    let status = non_interactive_command(&launcher)
        .args(["daemon", "restart"])
        .status()
        .map_err(|error| format!("重启升级后的 Daemon 失败: {error}"))?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("重启升级后的 Daemon 失败，exit={status}"))
}

fn garbage_collect_releases(root: &Path) -> Result<(), String> {
    let releases_dir = root.join(VERSIONS_DIR);
    if !releases_dir.is_dir() {
        return Ok(());
    }
    let protected = protected_release_paths(root, &releases_dir)?;
    let entries =
        fs::read_dir(&releases_dir).map_err(|error| format!("读取 release 目录失败: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取 release 条目失败: {error}"))?;
        let path = entry.path();
        if !entry
            .file_type()
            .map_err(|error| format!("读取 release 条目类型失败: {error}"))?
            .is_dir()
            || entry.file_name().to_string_lossy().starts_with('.')
        {
            continue;
        }
        let canonical =
            fs::canonicalize(&path).map_err(|error| format!("解析 release 路径失败: {error}"))?;
        if !protected.contains(&canonical) {
            fs::remove_dir_all(&path).map_err(|error| format!("删除过期 release 失败: {error}"))?;
        }
    }
    let previous_manifest = root.join(PREVIOUS_MANIFEST);
    if previous_manifest.exists() {
        let remove_previous = active_manifest_release(root, PREVIOUS_MANIFEST)
            .map(|path| {
                fs::canonicalize(path)
                    .map(|canonical| !protected.contains(&canonical))
                    .unwrap_or(true)
            })
            .unwrap_or(true);
        if remove_previous {
            fs::remove_file(previous_manifest)
                .map_err(|error| format!("删除过期 previous manifest 失败: {error}"))?;
        }
    }
    Ok(())
}

fn protected_release_paths(root: &Path, releases_dir: &Path) -> Result<BTreeSet<PathBuf>, String> {
    let mut protected = BTreeSet::new();
    for manifest_name in [CURRENT_MANIFEST] {
        match active_manifest_release(root, manifest_name) {
            Ok(path) => {
                protected.insert(
                    fs::canonicalize(path)
                        .map_err(|error| format!("解析 {manifest_name} 版本失败: {error}"))?,
                );
            }
            Err(_error) if !root.join(manifest_name).exists() => {}
            Err(error) => return Err(error),
        }
    }
    let lease_dir = root.join(STATE_DIR).join(RUNTIME_RELEASE_LEASES_DIR);
    if !lease_dir.exists() {
        return Ok(protected);
    }
    // 目录可能在 exists 与 read_dir 之间消失：最后一份租约被持有者收口时整目录也就不
    // 再需要，此时没有运行中的 release 要保护，不能把整轮回收一起判死。
    let leases = match fs::read_dir(&lease_dir) {
        Ok(leases) => leases,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(protected),
        Err(error) => return Err(format!("读取运行 release 租约失败: {error}")),
    };
    for lease in leases {
        // 列举失败一律放弃回收：读不到的条目可能就是运行中的 release。
        let lease = lease.map_err(|error| format!("读取运行 release 租约条目失败: {error}"))?;
        if !lease
            .file_type()
            .map_err(|error| format!("读取运行 release 租约类型失败: {error}"))?
            .is_file()
        {
            return Err("运行 release 租约目录包含非文件条目".to_owned());
        }
        // 租约在列举与读取之间消失：持有者进程已收口并删掉了自己的租约，
        // 这一份不再保护任何 release。
        let Some(target) = read_release_lease(&lease.path())? else {
            continue;
        };
        if target.trim().is_empty() {
            return Err("运行 release 租约为空".to_owned());
        }
        let pid = lease
            .path()
            .file_stem()
            .and_then(|value| value.to_str())
            .and_then(|value| value.parse::<u32>().ok());
        if pid.is_some_and(|value| !release_owner_alive(value)) {
            // 租约可能在「判定失效」与「删除」之间被持有者自己收口：NotFound 说明这份
            // 失效租约已经消失，属于幂等成功。整轮回收不能因为一条竞争消失的租约判死。
            match fs::remove_file(lease.path()) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!("删除失效运行 release 租约失败: {error}"));
                }
            }
            continue;
        }
        let release = fs::canonicalize(target.trim())
            .map_err(|error| format!("解析运行 release 租约失败: {error}"))?;
        validate_managed_release_path(&release, releases_dir, "运行租约")?;
        protected.insert(release);
    }
    Ok(protected)
}

/// 读取一份运行 release 租约；条目在列举之后被持有者删除时返回 `None`。
///
/// 持有者进程收口时会删掉自己的租约文件，回收扫描与这条收口天然并发。租约消失意味着
/// 那份 release 已经不再被任何进程使用，属于正常收口而不是读取故障。
fn read_release_lease(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(target) => Ok(Some(target)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("读取运行 release 租约失败: {error}")),
    }
}

fn release_owner_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    #[cfg(windows)]
    return non_interactive_command("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .ok()
        .is_some_and(|output| {
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).contains(&pid.to_string())
        });
    #[cfg(unix)]
    return non_interactive_command("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .is_ok_and(|status| status.success());
    #[cfg(not(any(windows, unix)))]
    true
}

fn validate_managed_release_path(
    release: &Path,
    releases_dir: &Path,
    source: &str,
) -> Result<(), String> {
    let expected_parent = fs::canonicalize(releases_dir)
        .map_err(|error| format!("解析受管 versions 目录失败: {error}"))?;
    let parent = release
        .parent()
        .ok_or_else(|| format!("{source} release 路径无父目录"))?;
    if fs::canonicalize(parent).ok().as_deref() != Some(expected_parent.as_path()) {
        return Err(format!("{source} release 路径不属于受管 releases 目录"));
    }
    Ok(())
}

fn smoke_test(binary: &Path) -> bool {
    non_interactive_command(binary)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_name_rejects_unsafe_values() {
        assert_eq!(
            release_name("1.2.3", "x86_64-pc-windows-msvc"),
            Ok("1.2.3".to_owned())
        );
        assert!(release_name("1/2", "target").is_err());
        assert!(release_name(".", "target").is_err());
        assert!(release_name("..", "target").is_err());
        assert!(release_name(".hidden", "target").is_err());
    }

    #[test]
    fn manifest_switches_to_new_target() {
        let root = axon_test_support::test_temp_dir();
        let versions = root.path().join(VERSIONS_DIR);
        let first = versions.join("first");
        let second = versions.join("second");
        fs::create_dir_all(&first).expect("首个版本目录应可创建");
        fs::create_dir_all(&second).expect("第二个版本目录应可创建");
        activate_release(root.path(), &first, None).expect("首个版本应可发布");
        activate_release(root.path(), &second, Some(&first)).expect("第二个版本应可发布");
        assert_eq!(
            active_release(root.path()).expect("当前版本应可解析"),
            second
        );
        assert_eq!(
            active_manifest_release(root.path(), PREVIOUS_MANIFEST).expect("回滚版本应可解析"),
            first
        );
    }

    #[test]
    fn release_gc_preserves_active_and_leased_releases() {
        let root = axon_test_support::test_temp_dir();
        let releases = root.path().join(VERSIONS_DIR);
        let current = create_release(&releases, "current-release");
        let previous = create_release(&releases, "previous-release");
        let leased = create_release(&releases, "leased-release");
        let obsolete = create_release(&releases, "obsolete-release");
        activate_release(root.path(), &current, None).expect("设置 current");
        activate_release(root.path(), &previous, Some(&current)).expect("设置 previous");
        let lease_dir = root.path().join(STATE_DIR).join(RUNTIME_RELEASE_LEASES_DIR);
        fs::create_dir_all(&lease_dir).expect("创建租约目录");
        fs::write(
            lease_dir.join(format!("{}.lease", std::process::id())),
            leased.to_string_lossy().as_bytes(),
        )
        .expect("写入租约");

        garbage_collect_releases(root.path()).expect("回收过期 release");

        assert!(!current.is_dir());
        assert!(previous.is_dir());
        assert!(leased.is_dir());
        assert!(!obsolete.exists());
        assert!(!root.path().join(PREVIOUS_MANIFEST).exists());
    }

    #[test]
    fn release_gc_fails_closed_when_lease_is_invalid() {
        let root = axon_test_support::test_temp_dir();
        let releases = root.path().join(VERSIONS_DIR);
        let current = create_release(&releases, "current-release");
        let obsolete = create_release(&releases, "obsolete-release");
        activate_release(root.path(), &current, None).expect("设置 current");
        let lease_dir = root.path().join(STATE_DIR).join(RUNTIME_RELEASE_LEASES_DIR);
        fs::create_dir_all(&lease_dir).expect("创建租约目录");
        fs::write(lease_dir.join("42.lease"), b"").expect("写入无效租约");

        assert!(garbage_collect_releases(root.path()).is_err());
        assert!(obsolete.exists());
    }

    #[test]
    fn vanished_release_lease_is_treated_as_already_released() {
        let root = axon_test_support::test_temp_dir();
        let lease = root.path().join("4242.lease");
        fs::write(&lease, b"release-dir").expect("写入租约");
        assert_eq!(
            read_release_lease(&lease).expect("读取租约"),
            Some("release-dir".to_owned())
        );
        // 持有者进程收口时删掉自己的租约，回收扫描正好在同一瞬间列举到了它。
        fs::remove_file(&lease).expect("持有者收口");
        assert_eq!(
            read_release_lease(&lease).expect("消失的租约不是回收故障"),
            None
        );
    }

    #[test]
    fn verify_archive_sha256_accepts_match_and_rejects_mismatch() {
        let dir = axon_test_support::test_temp_dir();
        let file = dir.path().join("axon.zip");
        fs::write(&file, b"axon-release-bytes").expect("写入测试包");
        let expected = axon_crypto::sha256_hex(b"axon-release-bytes");
        assert!(verify_archive_sha256(&file, &expected).is_ok());
        assert!(verify_archive_sha256(&file, &expected.to_ascii_uppercase()).is_ok());
        assert!(verify_archive_sha256(&file, "").is_err());
        assert!(verify_archive_sha256(&file, "short").is_err());
        let err = verify_archive_sha256(&file, &"0".repeat(64)).expect_err("不匹配应失败");
        assert!(err.contains("SHA-256 校验失败"));
    }

    #[test]
    fn copy_dir_recursive_mirrors_nested_release_tree() {
        let root = axon_test_support::test_temp_dir();
        let source = root
            .path()
            .join("staging")
            .join("extract")
            .join("axon-1.2.3");
        fs::create_dir_all(source.join("launcher")).expect("创建源目录");
        fs::write(source.join("axon.exe"), b"cli").expect("写入二进制");
        fs::write(
            source.join("launcher").join("axon-launcher.exe"),
            b"launcher",
        )
        .expect("写入 launcher");

        // 兜底路径必须与 rename 落地出同样的树：少一层目录，launcher 与 desktop 都会失联。
        let target = root.path().join(VERSIONS_DIR).join("1.2.3");
        copy_dir_recursive(&source, &target).expect("复制 release");

        assert_eq!(
            fs::read(target.join("axon.exe")).expect("读取二进制"),
            b"cli"
        );
        assert_eq!(
            fs::read(target.join("launcher").join("axon-launcher.exe")).expect("读取 launcher"),
            b"launcher"
        );
    }

    fn create_release(releases: &Path, name: &str) -> PathBuf {
        let release = releases.join(name);
        fs::create_dir_all(&release).expect("创建 release");
        release
    }
}
