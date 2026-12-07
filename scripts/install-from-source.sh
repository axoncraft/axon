#!/usr/bin/env sh
set -eu

# 进程树守卫。
#
# 安装会停止 Daemon 并替换版本目录里的二进制。脚本若由 Axon 自己派生（例如经 Axon 会话
# 的内置 shell 执行），停 Daemon 就会把本脚本连同发起安装的父进程一起结束，安装必然
# 半途而废，机器停在「旧二进制 + Daemon 已停」的半成品状态。
#
# 这里沿父进程链向上找 axon / axon-desktop / axon-launcher 的映像名，命中即拒绝并要求在
# 独立进程树中重跑。ps(1) 取不到父进程（受限容器、精简系统）时按「不在 Axon 树内」放行：
# 守卫的价值是拦住已知的自伤路径，不能因此拦住正常安装。
axon_install_guard() {
    pid=$$
    depth=0
    while [ "${depth}" -lt 16 ]; do
        ppid=$(ps -o ppid= -p "${pid}" 2>/dev/null | tr -d ' ' || true)
        [ -n "${ppid}" ] || return 0
        case "${ppid}" in
            *[!0-9]*) return 0 ;;
        esac
        [ "${ppid}" -gt 0 ] || return 0
        comm=$(ps -o comm= -p "${ppid}" 2>/dev/null | tr -d ' ' || true)
        base=${comm##*/}
        case "${base}" in
            axon|axon-desktop|axon-launcher)
                printf '%s\n' \
                    "[axon] 检测到安装脚本运行在 Axon 自己的进程树内（祖先进程 ${base}，PID ${ppid}）。" \
                    '安装会停止 Daemon 并替换二进制，等于把发起本次安装的进程一起结束，结果必然半途而废。' \
                    '请在独立进程树中重新执行：另开一个终端窗口再运行本脚本，不要从 Axon 会话或内置终端里发起。' >&2
                exit 1
                ;;
        esac
        pid=${ppid}
        depth=$((depth + 1))
    done
    return 0
}

axon_install_guard

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "${SCRIPT_DIR}/.." && pwd)
# 与发行版使用相同默认目录；构建和 JSON 读取都依赖 Node。
command -v node >/dev/null 2>&1 || { printf '%s\n' '未找到 Node.js。' >&2; exit 1; }
command -v npm >/dev/null 2>&1 || { printf '%s\n' '未找到 npm。' >&2; exit 1; }
cd "${REPO_ROOT}"
INSTALL_ROOT=${AXON_INSTALL_ROOT:-${HOME}/.axon/bin}
INSTALL_DIR=${AXON_INSTALL_DIR:-${INSTALL_ROOT}}
LAUNCHER_DIR=${INSTALL_ROOT}/launcher
LAUNCHER_BIN=${LAUNCHER_DIR}/axon-launcher
VERSIONS_DIR=${INSTALL_ROOT}/versions
CURRENT_FILE=${INSTALL_ROOT}/current.json
OLD_AXON_BIN=$(command -v axon || true)
STAGING_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/axon-source-install.XXXXXX")
DAEMON_STOPPED=0

cleanup() { rm -rf -- "${STAGING_ROOT}"; }
restore_daemon() {
    status=$?
    if [ "${status}" -ne 0 ] && [ "${DAEMON_STOPPED}" -eq 1 ] && [ -x "${LAUNCHER_BIN}" ]; then
        "${LAUNCHER_BIN}" daemon start >/dev/null 2>&1 || true
    fi
    cleanup
    exit "${status}"
}
trap restore_daemon EXIT

# 安装成功后把桌面端拉起来。
#
# 只对有图形会话的机器拉起：Linux 看 DISPLAY 与 WAYLAND_DISPLAY，macOS 视为可用，
# 其它平台（含无图形会话的服务器与远程会话）跳过。入口一律走稳定 launcher 的 desktop
# 转发，stdio 全部丢弃并放到后台，安装脚本不等待窗口出现，也不会被终端关闭时的 SIGHUP 带走。
# 拉起只做尽力验证：2 秒内 launcher 提前退出就告警，绝不改写安装结果。
launch_desktop() {
    if [ ! -x "${LAUNCHER_BIN}" ]; then
        printf '%s\n' '[axon] 未找到稳定 launcher，跳过拉起桌面端。'
        return 0
    fi
    case "$(uname -s)" in
        Linux)
            if [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ]; then
                printf '%s\n' '[axon] 当前没有图形会话（DISPLAY 与 WAYLAND_DISPLAY 均为空），跳过拉起桌面端。'
                return 0
            fi
            ;;
        Darwin) ;;
        *)
            printf '%s\n' '[axon] 当前平台不支持自动拉起桌面端，跳过。'
            return 0
            ;;
    esac
    if command -v pgrep >/dev/null 2>&1 && pgrep -x axon-desktop >/dev/null 2>&1; then
        printf '%s\n' '[axon] 桌面端已在运行，不重复拉起。'
        return 0
    fi
    nohup "${LAUNCHER_BIN}" desktop >/dev/null 2>&1 &
    desktop_launcher_pid=$!
    desktop_attempts=0
    while [ "${desktop_attempts}" -lt 10 ]; do
        if ! kill -0 "${desktop_launcher_pid}" 2>/dev/null; then
            printf '%s\n' '[axon] 桌面端启动后退出了，请手动运行 axon desktop 排查原因。'
            return 0
        fi
        sleep 0.2
        desktop_attempts=$((desktop_attempts + 1))
    done
    printf '%s\n' '[axon] 桌面端已启动。'
    return 0
}

# 准备阶段一律不动运行态。
#
# 编译要好几分钟，期间停掉 Daemon 等于把后台任务、定时调度与网关连接一起掐断；
# 真正需要停机的只有「替换版本目录」那几步。凡是编译、自检、取版本号与暂存目录
# 拷贝这类工作，全部排在停机之前完成。
# 锁文件没变且 node_modules 就绪时不重装：npm ci 会把整棵依赖树删掉再还原，
# 实测 30 到 90 秒，而锁文件未变时还原结果与现状完全一致。
# 时间比较用 find -newer：POSIX sh 的 test 没有 -nt（那是 bash 扩展），本脚本 shebang 就是 sh。
UI_DIR="${REPO_ROOT}/crates/axon-desktop/ui"
UI_DEPS_STALE=0
if [ ! -d "${UI_DIR}/node_modules" ]; then
    UI_DEPS_STALE=1
elif [ -f "${UI_DIR}/package-lock.json" ] && [ -n "$(find "${UI_DIR}/package-lock.json" -newer "${UI_DIR}/node_modules" 2>/dev/null)" ]; then
    UI_DEPS_STALE=1
fi
if [ "${UI_DEPS_STALE}" -eq 1 ]; then
    (cd "${UI_DIR}" && npm ci && npm run build)
else
    printf '%s\n' '[axon] package-lock 未变且 node_modules 就绪，跳过 npm ci。'
    (cd "${UI_DIR}" && npm run build)
fi

# 可选编译缓存：AXON_INSTALL_SCCACHE=1 时用 sccache 复用对象文件。
# 默认不开——改变 RUSTC_WRAPPER 会让 cargo 判定所有 crate 需重编，首次安装要多付一次全量代价；
# 它适合反复重装或跨 worktree 交叉安装的场景，能命中未改动的依赖产物。
if [ "${AXON_INSTALL_SCCACHE:-0}" = "1" ]; then
    if command -v sccache >/dev/null 2>&1; then
        sccache --start-server >/dev/null 2>&1 || true
        RUSTC_WRAPPER=sccache
        export RUSTC_WRAPPER
        printf '%s\n' '[axon] 编译缓存：RUSTC_WRAPPER=sccache'
    else
        printf '%s\n' '[axon] 请求了 sccache 但未找到，按普通编译继续。'
    fi
fi

if command -v rustup >/dev/null 2>&1; then
    ACTIVE_TOOLCHAIN=$(CDPATH= cd -- "${REPO_ROOT}" && rustup show active-toolchain | awk '{print $1}')
    if [ -n "${ACTIVE_TOOLCHAIN}" ]; then
        rustup run "${ACTIVE_TOOLCHAIN}" cargo build --release --locked -p axon-cli -p axon-desktop -p axon-launcher
    else
        cargo build --release --locked -p axon-cli -p axon-desktop -p axon-launcher
    fi
else
    CARGO_BIN=$(command -v cargo || true)
    if [ -z "${CARGO_BIN}" ] && [ -x "${HOME}/.cargo/bin/cargo" ]; then CARGO_BIN="${HOME}/.cargo/bin/cargo"; fi
    if [ -z "${CARGO_BIN}" ]; then printf '%s\n' '未找到 cargo，请先安装 Rust 工具链。' >&2; exit 1; fi
    "${CARGO_BIN}" build --release --locked -p axon-cli -p axon-desktop -p axon-launcher
fi

RELEASE_BIN="${REPO_ROOT}/target/release"
CLI_BIN="${RELEASE_BIN}/axon"
DESKTOP_BIN="${RELEASE_BIN}/axon-desktop"
BUILT_LAUNCHER="${RELEASE_BIN}/axon-launcher"
for binary in "${CLI_BIN}" "${DESKTOP_BIN}" "${BUILT_LAUNCHER}"; do
    if [ ! -x "${binary}" ]; then printf '%s\n' "编译完成但缺少二进制：${binary}" >&2; exit 1; fi
done
"${CLI_BIN}" --version >/dev/null
"${DESKTOP_BIN}" --self-check >/dev/null

VERSION=$("${CLI_BIN}" --version | awk '{print $NF}')
RELEASE_ID="${VERSION}"
RELEASE_DIR="${VERSIONS_DIR}/${RELEASE_ID}"
STAGED_RELEASE="${VERSIONS_DIR}/.staging.$$"
# 上一次中断留下的暂存目录先清掉；它不在任何版本的生效路径上，删它不影响运行态。
for leftover in "${VERSIONS_DIR}"/.staging.*; do
    [ -d "${leftover}" ] || continue
    rm -rf -- "${leftover}"
done
mkdir -p "${STAGED_RELEASE}" "${LAUNCHER_DIR}" "${INSTALL_DIR}"
cp "${CLI_BIN}" "${STAGED_RELEASE}/axon"
cp "${DESKTOP_BIN}" "${STAGED_RELEASE}/axon-desktop"
chmod 755 "${STAGED_RELEASE}/axon" "${STAGED_RELEASE}/axon-desktop"

# 停机窗口从这里开始，到版本目录替换完成为止。
#
# 顺序固定：先停 Daemon（它可能正在领取任务与写运行态），再停桌面端（它持有
# versions 目录内的映像文件锁）。两者都停了，下面的删除与替换才不会被占用卡住。
if [ -x "${LAUNCHER_BIN}" ]; then
    "${LAUNCHER_BIN}" daemon stop >/dev/null 2>&1 || true
    DAEMON_STOPPED=1
    attempts=0
    while "${LAUNCHER_BIN}" daemon status | node -e 'let s="";process.stdin.on("data",c=>s+=c);process.stdin.on("end",()=>{try{process.exit(JSON.parse(s).running?0:1)}catch{process.exit(1)}})'; do
        attempts=$((attempts + 1)); if [ "${attempts}" -ge 300 ]; then printf '%s\n' 'Daemon 停止超时。' >&2; exit 1; fi
        sleep 0.2
    done
fi
pkill -x axon-desktop >/dev/null 2>&1 || true

rm -rf "${RELEASE_DIR}"
mv "${STAGED_RELEASE}" "${RELEASE_DIR}"
cp "${BUILT_LAUNCHER}" "${LAUNCHER_BIN}"
chmod 755 "${LAUNCHER_BIN}"
printf '{"versionId":"%s"}\n' "${RELEASE_ID}" > "${INSTALL_ROOT}/.current.$$"
mv -f "${INSTALL_ROOT}/.current.$$" "${CURRENT_FILE}"
rm -f "${HOME}/.cargo/bin/axon" "${HOME}/.cargo/bin/axon-desktop"
cat > "${INSTALL_DIR}/axon" <<EOF
#!/usr/bin/env sh
exec "${LAUNCHER_BIN}" "\$@"
EOF
chmod 755 "${INSTALL_DIR}/axon"

# 固定版本目录只保留当前 CLI 版本，旧哈希 release 不再参与运行。
for release in "${VERSIONS_DIR}"/*; do
    [ -d "${release}" ] || continue
    release_id=$(basename "${release}")
    case "${release_id}" in
        .*) continue ;;
    esac
    [ "${release_id}" = "${RELEASE_ID}" ] || rm -rf -- "${release}"
done

# 停机窗口到此结束：新版本已经就位，马上把后台服务带回来。
# 配置初始化排在这里而不是准备阶段，是因为它要用刚替换好的 launcher；
# 它只在配置文件缺失或为空时才真的执行。
PROFILE="${HOME}/.profile"
case "${SHELL:-sh}" in */bash) PROFILE="${HOME}/.bashrc";; */zsh) PROFILE="${ZDOTDIR:-${HOME}}/.zshrc";; */fish) PROFILE="${HOME}/.config/fish/config.fish";; esac
mkdir -p "$(dirname -- "${PROFILE}")"
TMP_PROFILE="${PROFILE}.axon.$$"
PATH_LINE="export PATH=\"${INSTALL_DIR}:\$PATH\""
case "${SHELL:-sh}" in */fish) PATH_LINE="fish_add_path \"${INSTALL_DIR}\"";; esac
if [ -f "${PROFILE}" ]; then grep -v '/axon/launcher' "${PROFILE}" | grep -vF "${PATH_LINE}" > "${TMP_PROFILE}" || true; else : > "${TMP_PROFILE}"; fi
printf '%s\n' "${PATH_LINE}" >> "${TMP_PROFILE}"
mv -f "${TMP_PROFILE}" "${PROFILE}"
export PATH="${INSTALL_DIR}:${PATH}"
CONFIG_PATH="${HOME}/.axon/config.toml"
if [ ! -s "${CONFIG_PATH}" ]; then
    "${LAUNCHER_BIN}" setup --provider-name openai --model gpt-4o --non-interactive --no-validate >/dev/null
fi
# daemon install / start 在「任务已注册」或「实例已存在」时会返回非零，而服务随后正常起来。
# Windows 版同一坑的现场证据：daemon 18:45:38 已在监听 3143，start 在 18:45:42 返回 1。
# 本脚本是 set -eu，非零会直接中断并连带跳过末尾的 launch_desktop（界面不被唤醒），
# 所以这里只告警，判据交给下面的 status 检查。
"${LAUNCHER_BIN}" daemon install || printf '%s\n' '[axon] daemon install 返回非零（可能已注册），继续。' >&2
"${LAUNCHER_BIN}" daemon start || printf '%s\n' '[axon] daemon start 返回非零（任务实例可能已存在），继续。' >&2
# 给 Daemon 起来的余量，再做一次非阻断判据：进程存活不等于服务可用，但这里不据此中断安装。
sleep 2
if ! "${LAUNCHER_BIN}" daemon status 2>/dev/null | grep -q '"running":true'; then
    printf '%s\n' '[axon] 警告：Daemon 未报告 running，请执行 axon daemon status 检查。' >&2
fi
printf '%s\n' "[axon] 源码安装完成：${RELEASE_DIR}"
launch_desktop
