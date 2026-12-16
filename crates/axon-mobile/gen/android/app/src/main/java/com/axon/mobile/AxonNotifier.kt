package com.axon.mobile

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.os.SystemClock
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat

object AxonNotifier {
  private const val CHANNEL_COMPLETED = "axon_turn_completed"
  private const val CHANNEL_QUESTION = "axon_question_pending"
  private const val CHANNEL_BACKGROUND = "axon_background_connection"
  private const val CHANNEL_UPDATE = "axon_app_update"
  private const val WAKE_LOCK_TAG = "axon:notifier"
  private const val WAKE_LOCK_TIMEOUT_MS = 3_000L

  const val BACKGROUND_NOTIFICATION_ID = 10001
  const val UPDATE_NOTIFICATION_ID = 10002
  private const val UPDATE_PROGRESS_MIN_INTERVAL_MS = 500L

  @Volatile
  private var channelsEnsured = false

  @Volatile
  private var lastUpdateProgressAtMs = 0L

  /** 系统是否允许本应用发通知；Android 13 以下无需运行时授权。 */
  @JvmStatic
  fun hasPermission(context: Context): Boolean {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
      return true
    }
    return ContextCompat.checkSelfPermission(
      context,
      Manifest.permission.POST_NOTIFICATIONS
    ) == PackageManager.PERMISSION_GRANTED
  }

  private fun ensureChannels(context: Context) {
    if (channelsEnsured || Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
      return
    }
    val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
      ?: return
    val completed = NotificationChannel(
      CHANNEL_COMPLETED,
      "回复完成",
      NotificationManager.IMPORTANCE_DEFAULT
    ).apply {
      description = "后台会话完成或中断时的结果提醒"
    }
    val question = NotificationChannel(
      CHANNEL_QUESTION,
      "等待确认",
      NotificationManager.IMPORTANCE_HIGH
    ).apply {
      description = "模型提问需要补充作答时的提醒"
    }
    val background = NotificationChannel(
      CHANNEL_BACKGROUND,
      "后台提醒状态",
      NotificationManager.IMPORTANCE_MIN
    ).apply {
      description = "保持与主机接收端通知链路连接"
      setShowBadge(false)
      setSound(null, null)
      enableLights(false)
      enableVibration(false)
      lockscreenVisibility = Notification.VISIBILITY_SECRET
    }
    val update = NotificationChannel(
      CHANNEL_UPDATE,
      "应用更新进度",
      NotificationManager.IMPORTANCE_LOW
    ).apply {
      description = "应用安装包后台下载进度与完成提醒"
      setShowBadge(false)
      setSound(null, null)
      enableLights(false)
      enableVibration(false)
    }
    manager.createNotificationChannels(listOf(completed, question, background, update))
    channelsEnsured = true
  }

  @JvmStatic
  fun buildBackgroundNotification(context: Context): Notification {
    ensureChannels(context)
    val launchIntent = Intent(context, MainActivity::class.java).apply {
      flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
    }
    val pendingFlags = PendingIntent.FLAG_UPDATE_CURRENT or
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) PendingIntent.FLAG_IMMUTABLE else 0
    val pendingIntent = PendingIntent.getActivity(
      context,
      BACKGROUND_NOTIFICATION_ID,
      launchIntent,
      pendingFlags
    )
    return NotificationCompat.Builder(context, CHANNEL_BACKGROUND)
      .setSmallIcon(R.drawable.ic_stat_axon)
      .setColor(0xFF2F6F5E.toInt())
      .setContentTitle("Axon 后台提醒运行中")
      .setContentText("点击打开 Axon")
      .setOngoing(true)
      .setSilent(true)
      .setShowWhen(false)
      .setOnlyAlertOnce(true)
      .setPriority(NotificationCompat.PRIORITY_MIN)
      .setVisibility(NotificationCompat.VISIBILITY_SECRET)
      .setCategory(NotificationCompat.CATEGORY_SERVICE)
      .setContentIntent(pendingIntent)
      .build()
  }

  @JvmStatic
  fun show(
    context: Context,
    channelId: String,
    notificationId: Int,
    title: String,
    body: String,
    deepLinkUri: String?
  ): Boolean {
    val powerManager = context.getSystemService(Context.POWER_SERVICE) as? PowerManager
    val wakeLock = runCatching {
      powerManager?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, WAKE_LOCK_TAG)?.apply {
        setReferenceCounted(false)
        acquire(WAKE_LOCK_TIMEOUT_MS)
      }
    }.getOrNull()

    return try {
      if (!hasPermission(context)) {
        return false
      }
      ensureChannels(context)

      val launchIntent = Intent(context, MainActivity::class.java).apply {
        flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        if (!deepLinkUri.isNullOrBlank()) {
          action = Intent.ACTION_VIEW
          data = Uri.parse(deepLinkUri)
        }
      }
      val pendingFlags = PendingIntent.FLAG_UPDATE_CURRENT or
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) PendingIntent.FLAG_IMMUTABLE else 0
      val pendingIntent = PendingIntent.getActivity(
        context,
        notificationId,
        launchIntent,
        pendingFlags
      )

      val resolvedChannel = if (channelId == CHANNEL_QUESTION) CHANNEL_QUESTION else CHANNEL_COMPLETED
      val builder = NotificationCompat.Builder(context, resolvedChannel)
        .setSmallIcon(R.drawable.ic_stat_axon)
        .setColor(0xFF2F6F5E.toInt())
        .setContentTitle(title)
        .setContentText(body)
        .setStyle(NotificationCompat.BigTextStyle().bigText(body))
        .setAutoCancel(true)
        .setContentIntent(pendingIntent)

      if (resolvedChannel == CHANNEL_QUESTION) {
        val actionIntent = Intent(launchIntent).apply {
          putExtra("axon_cancel_notification_id", notificationId)
        }
        val actionPendingIntent = PendingIntent.getActivity(
          context,
          notificationId xor 0x5A5A,
          actionIntent,
          pendingFlags,
        )
        builder
          .setPriority(NotificationCompat.PRIORITY_HIGH)
          .setCategory(NotificationCompat.CATEGORY_MESSAGE)
          .addAction(0, "立即确认", actionPendingIntent)
      }

      NotificationManagerCompat.from(context).notify(notificationId, builder.build())
      true
    } catch (_: Throwable) {
      false
    } finally {
      if (wakeLock?.isHeld == true) {
        runCatching { wakeLock.release() }
      }
    }
  }

  /** 更新后台下载进度通知（静默且带节流，避免系统通知限流）。 */
  @JvmStatic
  fun showUpdateProgress(
    context: Context,
    title: String,
    body: String,
    percent: Int,
    indeterminate: Boolean,
  ) {
    if (!hasPermission(context)) return
    val now = SystemClock.elapsedRealtime()
    if (now - lastUpdateProgressAtMs < UPDATE_PROGRESS_MIN_INTERVAL_MS) return
    lastUpdateProgressAtMs = now
    ensureChannels(context)
    val launchIntent = Intent(context, MainActivity::class.java).apply {
      flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
    }
    val pendingFlags = PendingIntent.FLAG_UPDATE_CURRENT or
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) PendingIntent.FLAG_IMMUTABLE else 0
    val pendingIntent = PendingIntent.getActivity(
      context,
      UPDATE_NOTIFICATION_ID,
      launchIntent,
      pendingFlags
    )
    val clamped = percent.coerceIn(0, 100)
    val builder = NotificationCompat.Builder(context, CHANNEL_UPDATE)
      .setSmallIcon(R.drawable.ic_stat_axon)
      .setColor(0xFF2F6F5E.toInt())
      .setContentTitle(title)
      .setContentText(body)
      .setOngoing(true)
      .setSilent(true)
      .setOnlyAlertOnce(true)
      .setProgress(100, clamped, indeterminate)
      .setCategory(NotificationCompat.CATEGORY_PROGRESS)
      .setContentIntent(pendingIntent)
    runCatching {
      NotificationManagerCompat.from(context).notify(UPDATE_NOTIFICATION_ID, builder.build())
    }
  }

  /** 更新下载完成提醒（附带打开更新确认弹层的深链）。 */
  @JvmStatic
  fun showUpdateReady(context: Context, title: String, body: String) {
    if (!hasPermission(context)) return
    lastUpdateProgressAtMs = 0L
    ensureChannels(context)
    val launchIntent = Intent(context, MainActivity::class.java).apply {
      flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
      action = Intent.ACTION_VIEW
      data = Uri.parse("axon://open-update")
      putExtra("axon_open_update", true)
    }
    val pendingFlags = PendingIntent.FLAG_UPDATE_CURRENT or
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) PendingIntent.FLAG_IMMUTABLE else 0
    val pendingIntent = PendingIntent.getActivity(
      context,
      UPDATE_NOTIFICATION_ID,
      launchIntent,
      pendingFlags
    )
    val builder = NotificationCompat.Builder(context, CHANNEL_UPDATE)
      .setSmallIcon(R.drawable.ic_stat_axon)
      .setColor(0xFF2F6F5E.toInt())
      .setContentTitle(title)
      .setContentText(body)
      .setOngoing(false)
      .setAutoCancel(true)
      .setProgress(0, 0, false)
      .setContentIntent(pendingIntent)
    runCatching {
      NotificationManagerCompat.from(context).notify(UPDATE_NOTIFICATION_ID, builder.build())
    }
  }

  /** 取消应用更新进度通知。 */
  @JvmStatic
  fun cancelUpdateNotification(context: Context) {
    lastUpdateProgressAtMs = 0L
    runCatching {
      NotificationManagerCompat.from(context).cancel(UPDATE_NOTIFICATION_ID)
    }
  }
}
