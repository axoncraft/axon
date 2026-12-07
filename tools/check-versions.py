#!/usr/bin/env python3
"""版本一致性门禁。

三处必须同源，任一处漂移都会让升级检测把用户带偏：
1. `Cargo.toml` 的 `[workspace.package].version` ——所有 Rust crate（前端 CLI、daemon、
   桌面端、移动端）唯一的版本事实；
2. `crates/axon-mobile/tauri.conf.json` 的 `version` ——打包进 APK/iOS 的版本；
3. 同文件的 `bundle.android.versionCode` ——Android 只认单调递增的整数，
   规则固定为 `major*10000 + minor*100 + patch`（0.0.5 → 5）。

桌面端 `tauri.conf.json` 不写 `version`（跟随 Cargo），因此这里只在它显式写版本时校验，
避免制造第二处真相源。
"""

import json
import pathlib
import re
import sys


ROOT = pathlib.Path(__file__).resolve().parents[1]


def fail(message: str) -> None:
    print("::error::" + message, file=sys.stderr)
    raise SystemExit(1)


def workspace_version() -> str:
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r"^\[workspace\.package\]\s*$", text, re.M)
    if match is None:
        fail("Cargo.toml 缺少 [workspace.package]")
    tail = text[match.end() :]
    version = re.search(r"^version\s*=\s*\"([^\"]+)\"", tail, re.M)
    if version is None:
        fail("[workspace.package] 缺少 version")
    return version.group(1)


def parse_semver(version: str) -> tuple[int, int, int]:
    parts = version.split(".")
    if len(parts) != 3 or any(not part.isdigit() for part in parts):
        fail(f"版本号必须是 x.y.z 形式：{version}")
    return int(parts[0]), int(parts[1]), int(parts[2])


def expected_code(version: str) -> int:
    major, minor, patch = parse_semver(version)
    return major * 10000 + minor * 100 + patch


def check_conf(path: pathlib.Path, expected: str) -> None:
    if not path.exists():
        fail(f"缺少配置文件：{path.relative_to(ROOT)}")
    data = json.loads(path.read_text(encoding="utf-8"))
    declared = data.get("version")
    if declared is not None and declared != expected:
        fail(
            f"{path.relative_to(ROOT)} 的 version={declared} 与 workspace.version={expected} 不一致"
        )
    android = (data.get("bundle") or {}).get("android") or {}
    code = android.get("versionCode")
    if code is not None and code != expected_code(expected):
        fail(
            f"{path.relative_to(ROOT)} 的 android.versionCode={code} 与规则"
            f"（{expected} → {expected_code(expected)}）不一致"
        )


def main() -> None:
    version = workspace_version()
    check_conf(ROOT / "crates/axon-mobile/tauri.conf.json", version)
    check_conf(ROOT / "crates/axon-desktop/tauri.conf.json", version)
    print(f"versions ok: {version} (android versionCode {expected_code(version)})")


if __name__ == "__main__":
    main()
