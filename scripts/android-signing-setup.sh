#!/usr/bin/env bash
# 生成 Android 发布签名密钥，并输出需要写入 GitHub Secrets 的五个值。
#
# 为什么必须由人来跑这一步：签名私钥等于发行身份，进仓库等于公开私钥；而换身份会让
# 已安装用户必须卸载重装。所以密钥只生成一次、由维护者保管，CI 只从 Secrets 读取。
#
# 用法（在仓库根执行）：
#   bash scripts/android-signing-setup.sh
#   ALIAS=axon-release FORCE=1 bash scripts/android-signing-setup.sh
#
# 产物默认落在 $HOME/.axon-android-signing/，不受版本控制。
# 上传完 Secrets 后请删除整个目录。
set -euo pipefail

ALIAS="${ALIAS:-axon-release}"
DNAME="${DNAME:-CN=Axon Release, OU=Release, O=Axon, C=CN}"
VALID_DAYS="${VALID_DAYS:-9125}"
OUTPUT_DIR="${OUTPUT_DIR:-$HOME/.axon-android-signing}"
FORCE="${FORCE:-0}"

if ! command -v keytool >/dev/null 2>&1; then
  echo "[signing] 未找到 keytool，请安装 JDK 并确保它在 PATH 上" >&2
  exit 1
fi

mkdir -p "$OUTPUT_DIR"
KEYSTORE="$OUTPUT_DIR/axon-release.jks"
if [ -f "$KEYSTORE" ] && [ "$FORCE" != "1" ]; then
  echo "[signing] 密钥已存在：$KEYSTORE" >&2
  echo "覆盖会更换发行身份（老用户必须卸载重装）。确认要覆盖时设置 FORCE=1。" >&2
  exit 1
fi

random_password() {
  # 去掉易混淆字符，长度 28；用 /dev/urandom 保证不可预测。
  LC_ALL=C tr -dc 'A-HJ-NP-Za-km-z2-9' < /dev/urandom | head -c 28
}

STORE_PASS="$(random_password)"
KEY_PASS="$STORE_PASS"

echo "[signing] 生成密钥……"
keytool -genkeypair \
  -keystore "$KEYSTORE" \
  -alias "$ALIAS" \
  -keyalg RSA \
  -keysize 4096 \
  -validity "$VALID_DAYS" \
  -dname "$DNAME" \
  -storepass "$STORE_PASS" \
  -keypass "$KEY_PASS" >/dev/null 2>&1

LIST_OUTPUT="$(keytool -list -v -keystore "$KEYSTORE" -alias "$ALIAS" -storepass "$STORE_PASS" 2>&1)"
FINGERPRINT="$(printf '%s\n' "$LIST_OUTPUT" | sed -n 's/.*SHA256: //p' | head -n 1 | tr -d ': ' | tr 'A-F' 'a-f')"
if [ -z "$FINGERPRINT" ]; then
  echo "[signing] 未能从 keytool 输出中取到 SHA-256 指纹" >&2
  exit 1
fi

BASE64="$(base64 < "$KEYSTORE" | tr -d '\n')"
SECRETS_FILE="$OUTPUT_DIR/secrets.txt"
{
  echo "# 写入 GitHub 仓库 Settings → Secrets and variables → Actions"
  echo "# 上传完成后请删除本目录（含 keystore 私钥）。"
  echo
  echo "ANDROID_KEYSTORE_BASE64=$BASE64"
  echo "ANDROID_KEYSTORE_PASSWORD=$STORE_PASS"
  echo "ANDROID_KEY_ALIAS=$ALIAS"
  echo "ANDROID_KEY_PASSWORD=$KEY_PASS"
  echo "ANDROID_CERT_SHA256=$FINGERPRINT"
} > "$SECRETS_FILE"
chmod 600 "$KEYSTORE" "$SECRETS_FILE" 2>/dev/null || true

echo
echo "[signing] 完成。需要写入仓库 Secrets 的五个值："
echo "  密钥库：$KEYSTORE"
echo "  取值文件：$SECRETS_FILE"
echo
echo "  ANDROID_KEYSTORE_BASE64   见取值文件（单行 base64，较长）"
echo "  ANDROID_KEYSTORE_PASSWORD 已生成（随机 28 位）"
echo "  ANDROID_KEY_ALIAS         $ALIAS"
echo "  ANDROID_KEY_PASSWORD      与 KEYSTORE_PASSWORD 相同"
echo "  ANDROID_CERT_SHA256       $FINGERPRINT"
echo
echo "注意：这把密钥一旦用于正式发行，就必须一直用同一把。"
echo "更换密钥意味着现有用户无法覆盖升级，必须先卸载再安装。"
