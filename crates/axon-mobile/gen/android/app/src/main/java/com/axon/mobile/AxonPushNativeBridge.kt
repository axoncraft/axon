package com.axon.mobile

import android.content.Context
import android.os.Build

object AxonPushNativeBridge {
  @Volatile
  private var libraryLoaded = false

  @Volatile
  private var initialized = false

  private fun ensureLibraryLoaded(): Boolean {
    if (libraryLoaded) return true
    synchronized(this) {
      if (libraryLoaded) return true
      return try {
        System.loadLibrary("axon_mobile_lib")
        libraryLoaded = true
        true
      } catch (_: Throwable) {
        false
      }
    }
  }

  @JvmStatic
  fun ensureInitialized(context: Context): Boolean {
    if (initialized) return true
    if (!ensureLibraryLoaded()) return false
    val appCtx = context.applicationContext ?: context
    val dataDir = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
      appCtx.dataDir.absolutePath
    } else {
      appCtx.applicationInfo.dataDir
    }
    return synchronized(this) {
      if (initialized) {
        true
      } else {
        try {
          val ok = nativeInitBackgroundBridge(appCtx, dataDir)
          if (ok) {
            initialized = true
          }
          ok
        } catch (_: Throwable) {
          false
        }
      }
    }
  }

  @JvmStatic
  fun setForeground(foreground: Boolean) {
    if (!ensureLibraryLoaded()) return
    runCatching { nativeSetForeground(foreground) }
  }

  @JvmStatic
  fun clearActivityContext() {
    if (!libraryLoaded) return
    runCatching { nativeClearActivityContext() }
  }

  @JvmStatic
  fun shouldRunBackgroundPush(): Boolean {
    if (!initialized) return false
    return runCatching { nativeShouldRunBackgroundPush() }.getOrDefault(false)
  }

  @JvmStatic
  fun startPushStream(reason: String) {
    if (!initialized) return
    runCatching { nativeStartPushStream(reason) }
  }

  @JvmStatic
  fun stopPushStream() {
    if (!libraryLoaded) return
    runCatching { nativeStopPushStream() }
  }

  @JvmStatic
  fun onNetworkChanged(available: Boolean) {
    if (!initialized) return
    runCatching { nativeOnNetworkChanged(available) }
  }

  @JvmStatic
  fun syncInboxOnce(): Int {
    if (!initialized) return -1
    return runCatching { nativeSyncInboxOnce() }.getOrDefault(-1)
  }

  /** 后台更新检查：返回网关 `/update/check` 的原始 JSON；未初始化或失败返回 null。 */
  @JvmStatic
  fun checkUpdateJson(): String? {
    if (!initialized) return null
    return runCatching { nativeCheckUpdateJson() }.getOrNull()
  }

  @JvmStatic
  private external fun nativeInitBackgroundBridge(context: Context, dataDir: String): Boolean

  @JvmStatic
  private external fun nativeSetForeground(foreground: Boolean)

  @JvmStatic
  private external fun nativeClearActivityContext()

  @JvmStatic
  private external fun nativeShouldRunBackgroundPush(): Boolean

  @JvmStatic
  private external fun nativeStartPushStream(reason: String)

  @JvmStatic
  private external fun nativeStopPushStream()

  @JvmStatic
  private external fun nativeOnNetworkChanged(available: Boolean)

  @JvmStatic
  private external fun nativeSyncInboxOnce(): Int

  @JvmStatic
  private external fun nativeCheckUpdateJson(): String?
}
