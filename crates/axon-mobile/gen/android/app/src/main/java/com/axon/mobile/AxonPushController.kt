package com.axon.mobile

import android.content.Context
import android.content.Intent
import androidx.core.content.ContextCompat
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import java.util.concurrent.TimeUnit

object AxonPushController {
  const val ACTION_START_OR_SYNC = "com.axon.mobile.action.START_OR_SYNC"
  const val EXTRA_REASON = "reason"

  private const val PERIODIC_WORK_NAME = "axon_push_periodic_inbox_sync"
  private const val IMMEDIATE_WORK_NAME = "axon_push_immediate_inbox_sync"

  @JvmStatic
  fun syncFromRust(context: Context, enabled: Boolean, hasProfile: Boolean, reason: String) {
    val appCtx = context.applicationContext ?: context
    if (!enabled || !hasProfile || !AxonNotifier.hasPermission(appCtx)) {
      stopAll(appCtx)
      return
    }
    schedulePeriodicFallback(appCtx)
    tryStartForegroundService(appCtx, reason, allowFallbackWork = true)
  }

  @JvmStatic
  fun onAppForegrounded(context: Context) {
    val appCtx = context.applicationContext ?: context
    if (!AxonPushNativeBridge.ensureInitialized(appCtx)) {
      return
    }
    if (!AxonPushNativeBridge.shouldRunBackgroundPush() || !AxonNotifier.hasPermission(appCtx)) {
      stopAll(appCtx)
      return
    }
    schedulePeriodicFallback(appCtx)
    tryStartForegroundService(appCtx, "app_foregrounded", allowFallbackWork = true)
  }

  @JvmStatic
  fun stopAll(context: Context) {
    val appCtx = context.applicationContext ?: context
    AxonPushNativeBridge.stopPushStream()
    runCatching { appCtx.stopService(Intent(appCtx, AxonPushService::class.java)) }
    runCatching {
      val manager = WorkManager.getInstance(appCtx)
      manager.cancelUniqueWork(PERIODIC_WORK_NAME)
      manager.cancelUniqueWork(IMMEDIATE_WORK_NAME)
    }
  }

  @JvmStatic
  fun tryStartForegroundService(context: Context, reason: String, allowFallbackWork: Boolean) {
    val appCtx = context.applicationContext ?: context
    if (!AxonNotifier.hasPermission(appCtx)) {
      return
    }
    val intent = Intent(appCtx, AxonPushService::class.java).apply {
      action = ACTION_START_OR_SYNC
      putExtra(EXTRA_REASON, reason)
    }
    try {
      ContextCompat.startForegroundService(appCtx, intent)
    } catch (_: Throwable) {
      // Android 12+ 在无豁免后台直接拉起 FGS 会抛出 ForegroundServiceStartNotAllowedException（或 IllegalStateException）；
      // 这里统一捕获后退化为 WorkManager /inbox 补偿，绝不闪退。
      if (allowFallbackWork) {
        enqueueImmediateInboxSync(appCtx)
      }
    }
  }

  @JvmStatic
  fun schedulePeriodicFallback(context: Context) {
    val appCtx = context.applicationContext ?: context
    if (!AxonNotifier.hasPermission(appCtx)) {
      return
    }
    val constraints = Constraints.Builder()
      .setRequiredNetworkType(NetworkType.CONNECTED)
      .build()
    val request = PeriodicWorkRequestBuilder<AxonPushWorker>(15, TimeUnit.MINUTES)
      .setConstraints(constraints)
      .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30, TimeUnit.SECONDS)
      .build()
    runCatching {
      WorkManager.getInstance(appCtx).enqueueUniquePeriodicWork(
        PERIODIC_WORK_NAME,
        ExistingPeriodicWorkPolicy.KEEP,
        request
      )
    }
  }

  @JvmStatic
  fun enqueueImmediateInboxSync(context: Context) {
    val appCtx = context.applicationContext ?: context
    if (!AxonNotifier.hasPermission(appCtx)) {
      return
    }
    val constraints = Constraints.Builder()
      .setRequiredNetworkType(NetworkType.CONNECTED)
      .build()
    val request = OneTimeWorkRequestBuilder<AxonPushWorker>()
      .setConstraints(constraints)
      .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 15, TimeUnit.SECONDS)
      .build()
    runCatching {
      WorkManager.getInstance(appCtx).enqueueUniqueWork(
        IMMEDIATE_WORK_NAME,
        ExistingWorkPolicy.REPLACE,
        request
      )
    }
  }
}
