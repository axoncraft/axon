# Axon 发布流水线 — Secrets 配置指南

## 必需 Secrets

安卓包没有签名就无法安装，因此这五项在打 tag 前必须配好：

| Secret | 说明 |
|---|---|
| `ANDROID_KEYSTORE_BASE64` | 安卓发布密钥库（`.jks`）的 Base64 单行文本 |
| `ANDROID_KEYSTORE_PASSWORD` | 密钥库密码 |
| `ANDROID_KEY_ALIAS` | 密钥别名，缺省 `axon-release` |
| `ANDROID_KEY_PASSWORD` | 密钥密码（当前与库密码相同） |
| `ANDROID_CERT_SHA256` | 证书 SHA-256 指纹，用于钉住发行身份 |

生成方式（在仓库根执行，产物落在 `$HOME/.axon-android-signing/`，不受版本控制）：

```powershell
pwsh -File scripts/android-signing-setup.ps1
```

```bash
bash scripts/android-signing-setup.sh
```

脚本会生成密钥、打印五个取值到 `secrets.txt`，并输出证书指纹。写入 Secrets 后请删除整个目录。

**这把密钥一旦用于正式发行就必须一直沿用**：更换密钥等于更换应用身份，已安装用户无法覆盖升级，必须先卸载再安装。流水线会用 `ANDROID_CERT_SHA256` 校验发布包的身份，指纹不符直接失败。

### 为什么安卓必需、其余平台可选

签名缺失的后果按平台完全不同：

| 平台 | 无签名时的后果 | 流水线处理 |
|---|---|---|
| Android | APK **无法安装**（`INSTALL_PARSE_FAILED_NO_CERTIFICATES`） | 缺密钥即失败 |
| Windows | 运行时弹 SmartScreen 提示 | 可降级发布 |
| macOS | Gatekeeper 拦截，需用户手动放行 | 可降级发布 |
| Linux | 无强制校验 | 可降级发布 |

所以只有安卓走 fail closed：宁可这次发布失败，也不要产出一个用户装不上的包。

## 可选 Secrets（签名增强）

### Windows Authenticode 签名

在 GitHub 仓库 Settings → Secrets → Actions 中添加：

| Secret                | 说明                                                     |
|-----------------------|----------------------------------------------------------|
| `WINDOWS_CERT_BASE64` | EV/OV 代码签名证书 .pfx 的 Base64 编码                    |
| `WINDOWS_CERT_PASSWORD` | .pfx 证书密码                                          |

### macOS Developer ID 签名 + 公证

需要 Apple Developer Program 成员资格（$99/年）。

| Secret                   | 说明                                     |
|--------------------------|------------------------------------------|
| `MACOS_CERT_BASE64`      | Developer ID Application .p12 证书 Base64 |
| `MACOS_CERT_PASSWORD`    | .p12 证书密码                             |
| `MACOS_TEAM_ID`          | Apple Developer Team ID （在 developer.apple.com 查看） |
| `MACOS_NOTARY_USER`      | Apple ID 邮箱（用于公证）                 |
| `MACOS_NOTARY_PASSWORD`  | App-Specific Password（在 appleid.apple.com 生成） |

### Linux GPG 签名

| Secret            | 说明                             |
|-------------------|----------------------------------|
| `GPG_PRIVATE_KEY` | GPG 私钥（`gpg --export-secret-key` 导出） |
| `GPG_PASSPHRASE`  | GPG 密钥密码                     |

## 签名触发机制

除安卓外，其余签名步骤均设置了 `continue-on-error: true`，**签名失败不会阻断发布**：

- Windows 签名：仅当 `secrets.WINDOWS_CERT_BASE64` 存在时执行
- macOS 签名：仅当 `secrets.MACOS_CERT_BASE64` 存在时执行
- macOS 公证：仅当 `secrets.MACOS_NOTARY_PASSWORD` 存在时执行
- Linux GPG：仅当 `secrets.GPG_PRIVATE_KEY` 存在时执行

**安卓是例外，不适用降级**：五项 Secret 缺任意一项，android job 直接失败，不会发布无签名 APK。
原因是未签名的 APK 在 Android 上根本无法安装，降级等于产出一个废包。

## 首次发布流程

```bash
# 1. 生成安卓签名密钥并写入 Secrets（五项，见上文）
pwsh -File scripts/android-signing-setup.ps1   # 或 bash scripts/android-signing-setup.sh

# 2. 其余平台的签名 Secrets 可按需留空

# 3. 打 tag
git tag v0.2.0
git push origin v0.2.0

# 4. 等待 GitHub Actions 完成 → Releases 页面即出现各类 Assets
```