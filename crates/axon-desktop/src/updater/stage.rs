//! 版本树原子预装、运行期租约、Skill 安全同步、配置切换与自更新中继。

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::archive::{
    copy_dir_recursive, ensure_executable, extract_archive, find_dir_named, find_file_recursive,
};
use crate::connection::relaunch;

const VERSIONS_DIR: &str = "versions";
const STATE_DIR: &str = "state";
const LEASES_DIR: &str = "runtime-release-leases";
const CURRENT_MANIFEST: &str = "current.json";
const PREVIOUS_MANIFEST: &str = "previous.json";
const INSTALL_LOCK: &str = "install.lock";
const BUNDLED_SKILL_STAGED: &str = ".bundled-skill";

static DESKTOP_LEASE_PATH: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

#[derive(Debug, Deserialize, Serialize)]
struct VersionManifest {
    #[serde(rename = "versionId")]
    version_id: String,
}

/// 预装或切换阶段错误。
#[derive(Debug)]
pub struct StageError {
    /// 面向用户的中文原因。
    pub reason: String,
    /// 面向用户的下一步动作提示。
    pub hint: String,
    /// 供折叠展开的技术细节。
    pub technical: String,
}

impl StageError {
    pub(super) fn new(
        reason: impl Into<String>,
        hint: impl Into<String>,
        technical: impl Into<String>,
    ) -> Self {
        Self {
            reason: reason.into(),
            hint: hint.into(),
            technical: technical.into(),
        }
    }
}

/// 桌面端受管运行租约：保护正在运行的旧版目录在自更新完成前不被 CLI/Daemon GC 删除。
pub fn acquire_runtime_release_lease() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let install_root = relaunch::install_root();
    if let Some(lease_path) = register_release_lease_for(&exe, &install_root, std::process::id()) {
        let mut slot = DESKTOP_LEASE_PATH
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(lease_path);
    }
}

/// 释放当前桌面进程登记的运行租约。
pub fn release_runtime_release_lease() {
    let path = DESKTOP_LEASE_PATH
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(path) = path {
        let _ = fs::remove_file(path);
    }
}

fn register_release_lease_for(exe: &Path, install_root: &Path, pid: u32) -> Option<PathBuf> {
    let resolved_exe = fs::canonicalize(exe).ok()?;
    let release_dir = resolved_exe.parent()?;
    let versions_dir = release_dir.parent()?;
    let resolved_versions = fs::canonicalize(install_root.join(VERSIONS_DIR)).ok()?;
    if versions_dir != resolved_versions {
        return None;
    }
    let lease_dir = install_root.join(STATE_DIR).join(LEASES_DIR);
    fs::create_dir_all(&lease_dir).ok()?;
    let lease_path = lease_dir.join(format!("{pid}.lease"));
    fs::write(&lease_path, release_dir.to_string_lossy().as_bytes()).ok()?;
    Some(lease_path)
}

/// 把已校验的后端包与桌面包解压、自检并原子落入 `<install_root>/versions/.staged.<version>/`。
///
/// 采用前导 `.` 命名，防止在用户点击「立即重启更新」前被 CLI/Daemon 的 Release GC 误删。
pub fn stage_version_tree(
    install_root: &Path,
    version: &str,
    backend_archive: &Path,
    desktop_archive: &Path,
    verify_smoke: bool,
) -> Result<PathBuf, StageError> {
    if !is_safe_version_id(version) {
        return Err(StageError::new(
            "远端版本号包含非法字符",
            "请前往发布页手动安装",
            format!("unsafe version id: {version}"),
        ));
    }
    let _lock = acquire_install_lock(install_root)?;
    let versions_dir = install_root.join(VERSIONS_DIR);
    fs::create_dir_all(&versions_dir).map_err(|error| {
        StageError::new(
            "无法创建版本目录",
            "检查安装目录写入权限后重试",
            format!("create_dir_all {}: {error}", versions_dir.display()),
        )
    })?;

    cleanup_stale_staging_dirs(&versions_dir, version);

    let staged_dir = staged_version_dir(&versions_dir, version);
    let axon_name = binary_name("axon");
    let desktop_name = binary_name("axon-desktop");
    if staged_dir.is_dir() && version_dir_ready(&staged_dir) {
        ensure_executable(&staged_dir.join(axon_name))?;
        ensure_executable(&staged_dir.join(desktop_name))?;
        if verify_smoke {
            verify_staged_binaries(&staged_dir.join(axon_name), &staged_dir.join(desktop_name))?;
        }
        return Ok(staged_dir);
    }

    let staging_dir = versions_dir.join(format!(".staging.{version}.{}", std::process::id()));
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    let backend_extract = staging_dir.join("backend");
    let desktop_extract = staging_dir.join("desktop");
    let payload_dir = staging_dir.join("payload");

    let stage_result = (|| -> Result<PathBuf, StageError> {
        fs::create_dir_all(&payload_dir).map_err(|error| {
            StageError::new(
                "无法创建更新暂存目录",
                "检查磁盘空间与权限后重试",
                format!("create_dir_all {}: {error}", payload_dir.display()),
            )
        })?;
        extract_archive(backend_archive, &backend_extract)?;
        extract_archive(desktop_archive, &desktop_extract)?;

        let extracted_axon = find_file_recursive(&backend_extract, axon_name).ok_or_else(|| {
            StageError::new(
                "后端压缩包缺少可执行文件",
                "请前往发布页手动下载安装包",
                format!("missing {axon_name} in {}", backend_archive.display()),
            )
        })?;
        let extracted_desktop =
            find_file_recursive(&desktop_extract, desktop_name).ok_or_else(|| {
                StageError::new(
                    "桌面端压缩包缺少可执行文件",
                    "请前往发布页手动下载安装包",
                    format!("missing {desktop_name} in {}", desktop_archive.display()),
                )
            })?;

        let staged_axon = payload_dir.join(axon_name);
        let staged_desktop = payload_dir.join(desktop_name);
        fs::copy(&extracted_axon, &staged_axon).map_err(|error| {
            StageError::new(
                "复制新版后端程序失败",
                "检查磁盘空间与权限后重试",
                format!("copy axon: {error}"),
            )
        })?;
        fs::copy(&extracted_desktop, &staged_desktop).map_err(|error| {
            StageError::new(
                "复制新版桌面程序失败",
                "检查磁盘空间与权限后重试",
                format!("copy axon-desktop: {error}"),
            )
        })?;
        ensure_executable(&staged_axon)?;
        ensure_executable(&staged_desktop)?;

        if verify_smoke {
            verify_staged_binaries(&staged_axon, &staged_desktop)?;
        }

        if let Some(skill_source) = find_dir_named(&backend_extract, "operate-axon")
            && skill_source.join("SKILL.md").is_file()
        {
            let _ = copy_dir_recursive(&skill_source, &payload_dir.join(BUNDLED_SKILL_STAGED));
        }

        if staged_dir.exists() {
            fs::remove_dir_all(&staged_dir).map_err(|error| {
                StageError::new(
                    "无法清理旧的未完成暂存版本目录",
                    "请确认没有其他进程占用后重试",
                    format!("remove {}: {error}", staged_dir.display()),
                )
            })?;
        }
        fs::rename(&payload_dir, &staged_dir).map_err(|error| {
            StageError::new(
                "提交暂存版本目录失败",
                "检查目录写入权限后重试",
                format!(
                    "rename {} -> {}: {error}",
                    payload_dir.display(),
                    staged_dir.display()
                ),
            )
        })?;
        Ok(staged_dir)
    })();

    let _ = fs::remove_dir_all(&staging_dir);
    stage_result
}

/// 切换 `current.json`、重启已安装的 Daemon 并通过中继进程拉起新版桌面端。
pub fn activate_and_relaunch(app: &tauri::AppHandle, version: &str) -> Result<(), StageError> {
    if !is_safe_version_id(version) {
        return Err(StageError::new(
            "目标版本号包含非法字符",
            "请前往发布页手动安装",
            format!("unsafe version id: {version}"),
        ));
    }
    let install_root = relaunch::install_root();
    let launcher = relaunch::resolve_launcher_at(&install_root).map_err(|error| {
        StageError::new(
            "无法找到稳定启动入口",
            "请使用官网安装脚本或 MSI 重新安装一次",
            error,
        )
    })?;
    let lock = acquire_install_lock(&install_root)?;
    let versions_dir = install_root.join(VERSIONS_DIR);
    let target_dir = promote_staged_version(&versions_dir, version)?;

    let previous = read_current_version(&install_root);
    if let Some(prev) = previous.as_deref()
        && prev != version
    {
        write_manifest(&install_root, PREVIOUS_MANIFEST, prev)?;
    }
    write_manifest(&install_root, CURRENT_MANIFEST, version)?;

    if let Err(error) = restart_daemon_if_installed(&launcher) {
        if let Some(prev) = previous.as_deref() {
            let _ = write_manifest(&install_root, CURRENT_MANIFEST, prev);
        }
        return Err(error);
    }

    let bundled_skill = target_dir.join(BUNDLED_SKILL_STAGED);
    if bundled_skill.is_dir() {
        if let Some(skills_dir) = default_user_skills_dir() {
            let _ = sync_bundled_skill(&bundled_skill, &skills_dir);
        }
        let _ = fs::remove_dir_all(&bundled_skill);
    }

    crate::conversation::stream::shared().close();
    drop(lock);

    let new_desktop_exe = target_dir.join(binary_name("axon-desktop"));
    if let Err(error) = relaunch::spawn_update_relay(&new_desktop_exe, std::process::id()) {
        if let Some(prev) = previous.as_deref() {
            let _lock = acquire_install_lock(&install_root);
            let _ = write_manifest(&install_root, CURRENT_MANIFEST, prev);
            let _ = restart_daemon_if_installed(&launcher);
        }
        return Err(StageError::new(
            "无法拉起新版桌面进程",
            "已自动回滚至旧版本，请手动重新打开 Axon 后重试",
            error,
        ));
    }

    super::download::cleanup_all_downloads(&install_root.join("downloads"));
    let app_handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        release_runtime_release_lease();
        app_handle.exit(0);
    });
    Ok(())
}

fn staged_version_dir(versions_dir: &Path, version: &str) -> PathBuf {
    versions_dir.join(format!(".staged.{version}"))
}

fn promote_staged_version(versions_dir: &Path, version: &str) -> Result<PathBuf, StageError> {
    let target_dir = versions_dir.join(version);
    if version_dir_ready(&target_dir) {
        return Ok(target_dir);
    }
    let staged_dir = staged_version_dir(versions_dir, version);
    if !version_dir_ready(&staged_dir) {
        return Err(StageError::new(
            "新版本文件不完整",
            "请重新下载更新后再安装",
            format!("missing binaries in {}", staged_dir.display()),
        ));
    }
    if target_dir.exists() {
        fs::remove_dir_all(&target_dir).map_err(|error| {
            StageError::new(
                "无法清理残缺版本目录",
                "请确认该版本没有残留进程后重试",
                format!("remove {}: {error}", target_dir.display()),
            )
        })?;
    }
    fs::rename(&staged_dir, &target_dir).map_err(|error| {
        StageError::new(
            "提交新版本目录失败",
            "检查目录写入权限后重试",
            format!(
                "rename {} -> {}: {error}",
                staged_dir.display(),
                target_dir.display()
            ),
        )
    })?;
    Ok(target_dir)
}

fn cleanup_stale_staging_dirs(versions_dir: &Path, active_version: &str) {
    let keep_staged = format!(".staged.{active_version}");
    let Ok(entries) = fs::read_dir(versions_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".staging.") || (name.starts_with(".staged.") && name != keep_staged) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn acquire_install_lock(root: &Path) -> Result<File, StageError> {
    fs::create_dir_all(root).map_err(|error| {
        StageError::new(
            "无法创建安装根目录",
            "检查安装目录权限后重试",
            format!("create_dir_all {}: {error}", root.display()),
        )
    })?;
    let lock_path = root.join(INSTALL_LOCK);
    let lock = File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| {
            StageError::new(
                "无法打开安装锁文件",
                "检查安装目录权限后重试",
                format!("open {}: {error}", lock_path.display()),
            )
        })?;
    lock.try_lock().map_err(|_| {
        StageError::new(
            "已有另一个安装或更新任务正在执行",
            "请等待当前安装完成后再试",
            "install.lock busy".to_owned(),
        )
    })?;
    Ok(lock)
}

fn version_dir_ready(dir: &Path) -> bool {
    dir.join(binary_name("axon")).is_file() && dir.join(binary_name("axon-desktop")).is_file()
}

fn binary_name(stem: &str) -> &'static str {
    match (cfg!(windows), stem) {
        (true, "axon") => "axon.exe",
        (true, "axon-desktop") => "axon-desktop.exe",
        (false, "axon") => "axon",
        (false, "axon-desktop") => "axon-desktop",
        _ => "",
    }
}

fn is_safe_version_id(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.starts_with('.')
        && !value.ends_with('.')
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

fn read_current_version(root: &Path) -> Option<String> {
    let bytes = fs::read(root.join(CURRENT_MANIFEST)).ok()?;
    let manifest: VersionManifest = serde_json::from_slice(&bytes).ok()?;
    is_safe_version_id(&manifest.version_id).then_some(manifest.version_id)
}

fn write_manifest(root: &Path, name: &str, version_id: &str) -> Result<(), StageError> {
    let payload = serde_json::to_vec(&VersionManifest {
        version_id: version_id.to_owned(),
    })
    .map_err(|error| StageError::new("序列化版本清单失败", "请重试", error.to_string()))?;
    let temp = root.join(format!(".{name}.{}.tmp", std::process::id()));
    fs::write(&temp, payload).map_err(|error| {
        StageError::new(
            "写入版本清单失败",
            "检查安装目录权限后重试",
            format!("write {}: {error}", temp.display()),
        )
    })?;
    fs::rename(&temp, root.join(name)).map_err(|error| {
        let _ = fs::remove_file(&temp);
        StageError::new(
            "切换版本清单失败",
            "检查安装目录权限后重试",
            format!("rename {name}: {error}"),
        )
    })
}

fn restart_daemon_if_installed(launcher: &Path) -> Result<(), StageError> {
    let status_out =
        crate::process::run_output(std::process::Command::new(launcher).args(["daemon", "status"]))
            .map_err(|error| {
                StageError::new(
                    "检查后台服务状态失败",
                    "请确认安装目录完整后重试",
                    format!("daemon status: {error}"),
                )
            })?;
    let report: serde_json::Value = match serde_json::from_slice(&status_out.stdout) {
        Ok(value) => value,
        Err(error) => {
            if !status_out.status.success() {
                let stderr = String::from_utf8_lossy(&status_out.stderr)
                    .trim()
                    .to_owned();
                return Err(StageError::new(
                    "读取后台服务状态失败",
                    "已回滚至旧版本，请稍后重试",
                    format!("daemon status exit={}: {stderr}", status_out.status),
                ));
            }
            return Err(StageError::new(
                "解析后台服务状态失败",
                "已回滚至旧版本，请稍后重试",
                format!("daemon status json: {error}"),
            ));
        }
    };
    if report.get("installed") != Some(&serde_json::Value::Bool(true)) {
        return Ok(());
    }
    let restart_out = crate::process::run_output(
        std::process::Command::new(launcher).args(["daemon", "restart"]),
    )
    .map_err(|error| {
        StageError::new(
            "重启后台服务失败",
            "已回滚至旧版本，请稍后重试",
            format!("daemon restart: {error}"),
        )
    })?;
    if !restart_out.status.success() {
        let stderr = String::from_utf8_lossy(&restart_out.stderr)
            .trim()
            .to_owned();
        return Err(StageError::new(
            "新版后台服务未能顺利重启",
            "已自动回滚至旧版本，请查看日志后重试",
            format!("daemon restart exit={}: {stderr}", restart_out.status),
        ));
    }
    Ok(())
}

fn verify_staged_binaries(axon_bin: &Path, desktop_bin: &Path) -> Result<(), StageError> {
    let meta = fs::metadata(desktop_bin).map_err(|error| {
        StageError::new("桌面程序校验失败", "请重新下载更新", error.to_string())
    })?;
    if meta.len() == 0 {
        return Err(StageError::new(
            "新版桌面程序文件为空",
            "请重新下载更新",
            format!("empty binary {}", desktop_bin.display()),
        ));
    }
    let output = crate::process::run_output(std::process::Command::new(axon_bin).arg("--version"))
        .map_err(|error| {
            StageError::new(
                "新版命令行程序无法启动",
                "系统环境或安全软件可能拦截了新程序，请前往发布页手动安装",
                format!("spawn --version: {error}"),
            )
        })?;
    if !output.status.success() {
        return Err(StageError::new(
            "新版程序自检未通过",
            "已取消切换版本，请稍后重试",
            format!("{} --version exit={}", axon_bin.display(), output.status),
        ));
    }
    Ok(())
}

fn default_user_skills_dir() -> Option<PathBuf> {
    let config = axon_config::ConfigLoader::default_user_config_path().ok()?;
    Some(config.parent()?.join("skills"))
}

/// 回滚安全地同步发行包内置 `operate-axon` 到用户 `skills_dir/operate-axon`，严格保留 `.revisions/`。
fn sync_bundled_skill(source: &Path, skills_dir: &Path) -> io::Result<()> {
    if !source.join("SKILL.md").is_file() {
        return Ok(());
    }
    fs::create_dir_all(skills_dir)?;
    let pid = std::process::id();
    let dest = skills_dir.join("operate-axon");
    let staging = skills_dir.join(format!(".operate-axon.tmp.{pid}"));
    let backup = skills_dir.join(format!(".operate-axon.old.{pid}"));
    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_dir_all(&backup);

    copy_dir_recursive(source, &staging)?;
    let revisions = dest.join(".revisions");
    let staged_revisions = staging.join(".revisions");
    if revisions.is_dir() {
        if staged_revisions.exists() {
            fs::remove_dir_all(&staged_revisions)?;
        }
        fs::rename(&revisions, &staged_revisions)?;
    }

    let had_dest = dest.exists();
    if had_dest && let Err(error) = fs::rename(&dest, &backup) {
        if staged_revisions.is_dir() && !revisions.exists() {
            let _ = fs::rename(&staged_revisions, &revisions);
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }

    if let Err(error) = fs::rename(&staging, &dest) {
        if had_dest && backup.exists() {
            let _ = fs::rename(&backup, &dest);
        }
        if dest.join(".revisions").is_dir() {
            // 已随 backup 恢复
        } else if staging.join(".revisions").is_dir() && dest.is_dir() {
            let _ = fs::rename(staging.join(".revisions"), dest.join(".revisions"));
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }

    if had_dest {
        let _ = fs::remove_dir_all(&backup);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        CURRENT_MANIFEST, PREVIOUS_MANIFEST, binary_name, promote_staged_version,
        read_current_version, register_release_lease_for, stage_version_tree, sync_bundled_skill,
        write_manifest,
    };
    use std::io::Write as _;

    fn create_zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        let options = zip::write::SimpleFileOptions::default();
        for (name, bytes) in entries {
            writer.start_file(*name, options).expect("写入 zip 条目");
            writer.write_all(bytes).expect("写入 zip 内容");
        }
        writer.finish().expect("完成 zip").into_inner()
    }

    #[test]
    fn stages_into_dot_prefixed_dir_promotes_and_preserves_skill_revisions() {
        let temp = axon_test_support::test_temp_dir();
        let install_root = temp.path().join("bin");
        let downloads = temp.path().join("dl");
        std::fs::create_dir_all(&downloads).expect("创建下载目录");

        let axon_bin = binary_name("axon");
        let desktop_bin = binary_name("axon-desktop");
        let backend_zip = downloads.join("backend.zip");
        let desktop_zip = downloads.join("desktop.zip");
        std::fs::write(
            &backend_zip,
            create_zip_bytes(&[
                (&format!("axon-0.0.9/{axon_bin}"), b"axon-bin"),
                ("axon-0.0.9/docs/skills/operate-axon/SKILL.md", b"new-skill"),
            ]),
        )
        .expect("写 backend zip");
        std::fs::write(
            &desktop_zip,
            create_zip_bytes(&[(&format!("axon-desktop-0.0.9/{desktop_bin}"), b"desktop-bin")]),
        )
        .expect("写 desktop zip");

        let staged = stage_version_tree(&install_root, "0.0.9", &backend_zip, &desktop_zip, false)
            .expect("预装版本树应成功");
        assert_eq!(
            staged.file_name().and_then(|v| v.to_str()),
            Some(".staged.0.0.9")
        );
        assert!(staged.join(axon_bin).is_file());
        assert!(staged.join(desktop_bin).is_file());
        assert!(staged.join(".bundled-skill/SKILL.md").is_file());

        let promoted = promote_staged_version(&install_root.join("versions"), "0.0.9")
            .expect("激活前重命名应成功");
        assert_eq!(promoted, install_root.join("versions/0.0.9"));
        assert!(!staged.exists());

        // 隔离验证 Skill 同步保留 .revisions/，绝不触碰真实 $HOME/.axon/skills/
        let skills_root = temp.path().join("skills");
        let old_rev = skills_root.join("operate-axon").join(".revisions");
        std::fs::create_dir_all(&old_rev).expect("创建历史 revisions");
        std::fs::write(old_rev.join("r1.md"), b"keep-me").expect("写入 revision");

        sync_bundled_skill(&promoted.join(".bundled-skill"), &skills_root).expect("同步 skill");
        assert_eq!(
            std::fs::read(skills_root.join("operate-axon/SKILL.md")).expect("读取新 skill"),
            b"new-skill"
        );
        assert_eq!(
            std::fs::read(skills_root.join("operate-axon/.revisions/r1.md"))
                .expect("保留 revision"),
            b"keep-me"
        );
    }

    #[test]
    fn registers_desktop_runtime_release_lease_for_managed_version() {
        let temp = axon_test_support::test_temp_dir();
        let install_root = temp.path().join("bin");
        let ver_dir = install_root.join("versions").join("0.0.8");
        std::fs::create_dir_all(&ver_dir).expect("创建版本目录");
        let exe = ver_dir.join(binary_name("axon-desktop"));
        std::fs::write(&exe, b"bin").expect("写入占位程序");

        let lease = register_release_lease_for(&exe, &install_root, 777).expect("应写入租约");
        assert!(lease.is_file());
        let recorded = std::fs::read_to_string(&lease).expect("读租约");
        assert_eq!(
            std::path::PathBuf::from(recorded),
            std::fs::canonicalize(&ver_dir).expect("canonical ver_dir")
        );
    }

    #[test]
    fn manifest_write_and_rollback_preserve_previous_version() {
        let temp = axon_test_support::test_temp_dir();
        write_manifest(temp.path(), CURRENT_MANIFEST, "0.0.8").expect("写 current");
        assert_eq!(read_current_version(temp.path()).as_deref(), Some("0.0.8"));
        write_manifest(temp.path(), PREVIOUS_MANIFEST, "0.0.8").expect("写 previous");
        write_manifest(temp.path(), CURRENT_MANIFEST, "0.0.9").expect("切换 current");
        assert_eq!(read_current_version(temp.path()).as_deref(), Some("0.0.9"));
        let prev =
            std::fs::read_to_string(temp.path().join(PREVIOUS_MANIFEST)).expect("读 previous");
        assert!(prev.contains("0.0.8"));
    }
}
