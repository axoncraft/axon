package com.axon.mobile

import android.content.Context
import org.json.JSONObject

/**
 * 后台周期任务里的新版本检查。
 *
 * 查询复用 Rust 侧实现（网关地址、Token、直连/隧道分流都在那边），这里只解析结果、
 * 发一条本地通知，并用 SharedPreferences 记住「已提醒过的版本」，同一版本不重复打扰。
 */
object AxonUpdateCheck {
  private const val PREFS_NAME = "axon_update_notice"
  private const val KEY_NOTIFIED_VERSION = "notified_version"
  private const val KEY_LAST_CHECK_MS = "last_check_ms"
  private const val CHANNEL_UPDATE = "axon_app_update"
  /** WorkManager 周期是 15 分钟，更新检查没必要跟着那么勤：6 小时一次足够。 */
  private const val CHECK_INTERVAL_MS = 6 * 60 * 60 * 1000L

  /** 有可用更新时弹通知；任何异常都吞掉，绝不影响推送主链路。 */
  @JvmStatic
  fun notifyIfAvailable(context: Context) {
    runCatching {
      if (!AxonNotifier.hasPermission(context)) return
      val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
      val now = System.currentTimeMillis()
      if (now - prefs.getLong(KEY_LAST_CHECK_MS, 0L) < CHECK_INTERVAL_MS) return
      val raw = AxonPushNativeBridge.checkUpdateJson() ?: return
      // 无论成败都记账：网络差的时候也别每 15 分钟反复打网关。
      prefs.edit().putLong(KEY_LAST_CHECK_MS, now).apply()
      if (raw.isEmpty()) return
      val payload = JSONObject(raw)
      if (!payload.optBoolean("update_available", false)) return
      val latest = payload.optString("latest").trim().removePrefix("v").removePrefix("V")
      if (latest.isEmpty()) return
      if (prefs.getString(KEY_NOTIFIED_VERSION, null) == latest) return
      val shown = AxonNotifier.show(
        context,
        CHANNEL_UPDATE,
        AxonNotifier.UPDATE_NOTIFICATION_ID,
        "发现新版本 v$latest",
        "点击打开 Axon 更新",
        null
      )
      if (shown) prefs.edit().putString(KEY_NOTIFIED_VERSION, latest).apply()
    }
  }
}
