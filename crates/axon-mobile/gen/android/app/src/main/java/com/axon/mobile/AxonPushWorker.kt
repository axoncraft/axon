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
    return when (AxonPushNativeBridge.syncInboxOnce()) {
      0, 1, 2, 3 -> Result.success()
      else -> Result.retry()
    }
  }
}
