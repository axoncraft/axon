package com.axon.mobile

import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.IBinder
import androidx.core.app.ServiceCompat

class AxonPushService : Service() {
  private var networkCallback: ConnectivityManager.NetworkCallback? = null

  override fun onCreate() {
    super.onCreate()
    if (!promoteToForeground()) {
      AxonPushController.enqueueImmediateInboxSync(this)
      stopSelf()
      return
    }
    AxonPushNativeBridge.ensureInitialized(this)
    registerNetworkObserver()
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    if (!promoteToForeground()) {
      AxonPushController.enqueueImmediateInboxSync(this)
      stopSelf()
      return START_NOT_STICKY
    }
    AxonPushNativeBridge.ensureInitialized(this)
    if (!AxonNotifier.hasPermission(this) || !AxonPushNativeBridge.shouldRunBackgroundPush()) {
      AxonPushNativeBridge.stopPushStream()
      stopSelf()
      return START_NOT_STICKY
    }
    val reason = intent?.getStringExtra(AxonPushController.EXTRA_REASON) ?: "service_start"
    AxonPushNativeBridge.startPushStream(reason)
    return START_STICKY
  }

  override fun onTaskRemoved(rootIntent: Intent?) {
    super.onTaskRemoved(rootIntent)
    // Android 12+ 划掉任务后禁止在回调内强起 FGS，仅安全触发一次性与周期 WorkManager 补偿。
    if (AxonPushNativeBridge.shouldRunBackgroundPush()) {
      AxonPushController.schedulePeriodicFallback(this)
      AxonPushController.enqueueImmediateInboxSync(this)
    }
  }

  override fun onDestroy() {
    unregisterNetworkObserver()
    AxonPushNativeBridge.stopPushStream()
    super.onDestroy()
  }

  override fun onBind(intent: Intent?): IBinder? = null

  private fun promoteToForeground(): Boolean {
    return try {
      val notification = AxonNotifier.buildBackgroundNotification(this)
      val serviceType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
        ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING
      } else {
        0
      }
      ServiceCompat.startForeground(
        this,
        AxonNotifier.BACKGROUND_NOTIFICATION_ID,
        notification,
        serviceType
      )
      true
    } catch (_: Throwable) {
      false
    }
  }

  private fun registerNetworkObserver() {
    if (networkCallback != null) return
    val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
    val callback = object : ConnectivityManager.NetworkCallback() {
      override fun onAvailable(network: Network) {
        AxonPushNativeBridge.onNetworkChanged(true)
      }

      override fun onLost(network: Network) {
        val active = runCatching { cm.activeNetwork != null }.getOrDefault(false)
        AxonPushNativeBridge.onNetworkChanged(active)
      }
    }
    val registered = runCatching {
      cm.registerDefaultNetworkCallback(callback)
      networkCallback = callback
      true
    }.getOrDefault(false)
    if (registered) {
      val initialOnline = runCatching { cm.activeNetwork != null }.getOrDefault(true)
      AxonPushNativeBridge.onNetworkChanged(initialOnline)
    }
  }

  private fun unregisterNetworkObserver() {
    val callback = networkCallback ?: return
    networkCallback = null
    val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
    runCatching { cm.unregisterNetworkCallback(callback) }
  }
}
