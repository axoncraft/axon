package com.axon.mobile

import android.app.Application
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner

class AxonApplication : Application(), DefaultLifecycleObserver {
  override fun onCreate() {
    super.onCreate()
    AxonPushNativeBridge.ensureInitialized(this)
    val lifecycle = ProcessLifecycleOwner.get().lifecycle
    val started = lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
    AxonPushNativeBridge.setForeground(started)
    lifecycle.addObserver(this)
  }

  override fun onStart(owner: LifecycleOwner) {
    AxonPushNativeBridge.setForeground(true)
    AxonPushController.onAppForegrounded(this)
  }

  override fun onStop(owner: LifecycleOwner) {
    AxonPushNativeBridge.setForeground(false)
  }
}
