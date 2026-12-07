package com.axon.mobile

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

class AxonBootReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent?) {
    val action = intent?.action ?: return
    if (action != Intent.ACTION_BOOT_COMPLETED && action != Intent.ACTION_MY_PACKAGE_REPLACED) {
      return
    }
    val appCtx = context.applicationContext ?: context
    val pending = goAsync()
    Thread(
      {
        try {
          if (AxonPushNativeBridge.ensureInitialized(appCtx) &&
            AxonPushNativeBridge.shouldRunBackgroundPush()
          ) {
            // Android 15 禁止从 BOOT_COMPLETED 直接拉起受限前台服务，仅安全调度 WorkManager 补偿。
            AxonPushController.schedulePeriodicFallback(appCtx)
            AxonPushController.enqueueImmediateInboxSync(appCtx)
          }
        } finally {
          pending.finish()
        }
      },
      "axon-boot-init"
    ).start()
  }
}
