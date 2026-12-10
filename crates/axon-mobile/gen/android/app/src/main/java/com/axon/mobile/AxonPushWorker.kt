package com.axon.mobile

import android.content.Context
import androidx.work.Worker
import androidx.work.WorkerParameters

class AxonPushWorker(
  appContext: Context,
  workerParams: WorkerParameters
) : Worker(appContext, workerParams) {
  override fun doWork(): Result {
    if (!AxonPushNativeBridge.ensureInitialized(applicationContext)) {
      return Result.retry()
    }
    if (!AxonPushNativeBridge.shouldRunBackgroundPush()) {
      AxonPushController.stopAll(applicationContext)
      return Result.success()
    }
    val sync = when (AxonPushNativeBridge.syncInboxOnce()) {
      0, 1, 2, 3 -> Result.success()
      else -> Result.retry()
    }
    // 补偿拉取之后再顺带看新版本：内部有 6 小时节流且失败一律吞掉，不拖累主链路。
    AxonUpdateCheck.notifyIfAvailable(applicationContext)
    return sync
  }
}
