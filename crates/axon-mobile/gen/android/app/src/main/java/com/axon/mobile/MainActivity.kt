package com.axon.mobile

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.media.AudioManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.view.KeyEvent
import android.view.View
import android.webkit.ConsoleMessage
import android.webkit.GeolocationPermissions
import android.webkit.JsPromptResult
import android.webkit.JsResult
import android.webkit.PermissionRequest
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebSettings
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.app.ActivityCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  private var mainWebView: WebView? = null
  private var pendingPermissionRequest: PermissionRequest? = null

  companion object {
    private const val MEDIA_PERMISSION_REQ_CODE = 4201
    private const val NOTIFICATION_PERMISSION_REQ_CODE = 4202
    private const val PERMISSION_PREFS = "axon.permissions"
    private const val KEY_NOTIFICATION_ASKED = "notification_asked"
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    AxonNativeUi.setActiveActivity(this)
    findViewById<View>(android.R.id.content)?.let { root ->
      ViewCompat.setOnApplyWindowInsetsListener(root) { view, insets ->
        val density = resources.displayMetrics.density.coerceAtLeast(1f)
        val bars = insets.getInsets(
          WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout(),
        )
        val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
        val gestures = insets.getInsets(WindowInsetsCompat.Type.systemGestures())
        val isGestureNav = AxonNativeUi.isGestureNavigation(this) ||
          gestures.left > bars.left ||
          gestures.right > bars.right
        val decor = window?.decorView
        val rootWidthPx = when {
          decor != null && decor.width > 0 -> decor.width
          view.width > 0 -> view.width
          else -> resources.displayMetrics.widthPixels
        }
        val rootHeightPx = when {
          decor != null && decor.height > 0 -> decor.height
          view.height > 0 -> view.height
          else -> resources.displayMetrics.heightPixels
        }
        val snapshot = AxonNativeUi.NativeInsetsSnapshot(
          safeTop = bars.top / density,
          safeRight = bars.right / density,
          safeBottom = bars.bottom / density,
          safeLeft = bars.left / density,
          imeBottom = ime.bottom / density,
          gestureLeft = gestures.left / density,
          gestureRight = gestures.right / density,
          navMode = if (isGestureNav) "gesture" else "buttons",
          rootWidth = rootWidthPx / density,
          rootHeight = rootHeightPx / density,
        )
        // 四边安全区与 IME 高度完全交由前端 CSS 变量单一管控，避免原生 padding 与前端 `--safe-*` 双重垫高。
        AxonNativeUi.updateNativeInsets(snapshot)
        dispatchNativeInsets(snapshot.toJsonString())
        insets
      }
      ViewCompat.requestApplyInsets(root)
    }
    cancelNotificationFromIntent(intent)
    val isOpenUpdate = intent?.dataString == "axon://open-update" ||
      intent?.getBooleanExtra("axon_open_update", false) == true
    if (!isOpenUpdate) {
      AxonDeepLinkBridge.record(intent?.dataString)
      AxonShareBridge.record(this, intent) { notifyNewIntent() }
    }
    maybeRequestNotificationPermission()

    onBackPressedDispatcher.addCallback(
      this,
      object : OnBackPressedCallback(true) {
        override fun handleOnBackPressed() {
          val webView = mainWebView
          if (webView == null) {
            moveTaskToBack(true)
            return
          }
          webView.evaluateJavascript(
            "(function(){ return window.__axonHandleBack ? window.__axonHandleBack() : false; })()"
          ) { result ->
            if (result != "true") {
              moveTaskToBack(true)
            }
          }
        }
      },
    )
  }

  /**
   * 首次启动申请一次通知权限（Android 13+）。
   *
   * 只问一次：之后被拒绝由设置页提示用户去系统设置开启，不在每次启动重复弹窗。
   */
  private fun maybeRequestNotificationPermission() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
      return
    }
    if (AxonNotifier.hasPermission(this)) {
      return
    }
    val prefs = getSharedPreferences(PERMISSION_PREFS, MODE_PRIVATE)
    if (prefs.getBoolean(KEY_NOTIFICATION_ASKED, false)) {
      return
    }
    prefs.edit().putBoolean(KEY_NOTIFICATION_ASKED, true).apply()
    window.decorView.post {
      ActivityCompat.requestPermissions(
        this,
        arrayOf(Manifest.permission.POST_NOTIFICATIONS),
        NOTIFICATION_PERMISSION_REQ_CODE,
      )
    }
  }

  private fun dispatchNativeInsets(insetsJson: String? = AxonNativeUi.latestNativeInsetsJson()) {
    val webView = mainWebView ?: return
    val capsJson = AxonNativeUi.deviceCapabilities(this)
    val shouldPushInsetsOnly = insetsJson != null && !capsJson.contains("\"insets\":{")
    webView.post {
      val script = if (shouldPushInsetsOnly) {
        "(function(){ if (window.__axonUpdateNativeInsets) { window.__axonUpdateNativeInsets($insetsJson); } if (window.__axonUpdateDeviceCapabilities) { window.__axonUpdateDeviceCapabilities($capsJson); } })()"
      } else {
        "(function(){ if (window.__axonUpdateDeviceCapabilities) { window.__axonUpdateDeviceCapabilities($capsJson); } })()"
      }
      webView.evaluateJavascript(script, null)
    }
  }

  /**
   * 把 App 内的硬件音量键统一路由到媒体流。
   *
   * WebView 的 Web Audio 不会让 AudioService 把当前活跃流判定为 STREAM_MUSIC
   * （Chromium issue 429192），系统于是按「最近调整过的流」兜底，实测在 MagicOS 上
   * 会落到通话音量，媒体音量纹丝不动。这里直接接管：Axon 在前台时音量键只调媒体
   * 音量，并照常弹出系统媒体音量条，避免播报时越按越静音。
   */
  override fun dispatchKeyEvent(event: KeyEvent): Boolean {
    val direction = when (event.keyCode) {
      KeyEvent.KEYCODE_VOLUME_UP -> AudioManager.ADJUST_RAISE
      KeyEvent.KEYCODE_VOLUME_DOWN -> AudioManager.ADJUST_LOWER
      else -> return super.dispatchKeyEvent(event)
    }
    if (event.action == KeyEvent.ACTION_UP) {
      return true
    }
    if (event.action != KeyEvent.ACTION_DOWN) {
      return super.dispatchKeyEvent(event)
    }
    val manager = getSystemService(Context.AUDIO_SERVICE) as? AudioManager
      ?: return super.dispatchKeyEvent(event)
    manager.adjustStreamVolume(AudioManager.STREAM_MUSIC, direction, AudioManager.FLAG_SHOW_UI)
    return true
  }

  override fun onConfigurationChanged(newConfig: Configuration) {
    super.onConfigurationChanged(newConfig)
    findViewById<View>(android.R.id.content)?.let { root ->
      ViewCompat.requestApplyInsets(root)
    }
    dispatchNativeInsets()
  }

  override fun onResume() {
    super.onResume()
    AxonNativeUi.setActiveActivity(this)
    AxonPushNativeBridge.setForeground(true)
    AxonPushController.onAppForegrounded(this)
    mainWebView?.evaluateJavascript(
      "(function(){ if (window.__axonOnAppForeground) { window.__axonOnAppForeground(); } })()",
      null,
    )
  }

  override fun onPause() {
    mainWebView?.evaluateJavascript(
      "(function(){ if (window.__axonOnAppBackground) { window.__axonOnAppBackground(); } })()",
      null,
    )
    super.onPause()
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    cancelNotificationFromIntent(intent)
    val isOpenUpdate = intent.dataString == "axon://open-update" ||
      intent.getBooleanExtra("axon_open_update", false)
    if (isOpenUpdate) {
      mainWebView?.evaluateJavascript(
        "(function(){ if (window.__axonOnOpenUpdate) { window.__axonOnOpenUpdate(); } })()",
        null,
      )
      return
    }
    AxonDeepLinkBridge.record(intent.dataString)
    AxonShareBridge.record(this, intent) { notifyNewIntent() }
    notifyNewIntent()
  }

  private fun notifyNewIntent() {
    if (isFinishing || isDestroyed) return
    mainWebView?.evaluateJavascript(
      "(function(){ if (window.__axonOnNewIntent) { window.__axonOnNewIntent(); } })()",
      null,
    )
  }

  override fun onDestroy() {
    AxonNativeUi.clearActiveActivity(this)
    AxonPushNativeBridge.clearActivityContext()
    pendingPermissionRequest?.deny()
    pendingPermissionRequest = null
    super.onDestroy()
  }

  override fun onRequestPermissionsResult(
    requestCode: Int,
    permissions: Array<out String>,
    grantResults: IntArray,
  ) {
    super.onRequestPermissionsResult(requestCode, permissions, grantResults)
    if (requestCode == NOTIFICATION_PERMISSION_REQ_CODE) {
      if (AxonNotifier.hasPermission(this)) {
        AxonPushController.onAppForegrounded(this)
      }
      return
    }
    if (requestCode == AxonNativeUi.LOCATION_PERMISSION_REQ_CODE) {
      AxonNativeUi.onLocationPermissionResult()
      return
    }
    if (requestCode != MEDIA_PERMISSION_REQ_CODE) {
      return
    }
    val req = pendingPermissionRequest ?: return
    pendingPermissionRequest = null
    val allowed = mutableListOf<String>()
    for (res in req.resources) {
      val androidPerm = when (res) {
        PermissionRequest.RESOURCE_AUDIO_CAPTURE -> Manifest.permission.RECORD_AUDIO
        PermissionRequest.RESOURCE_VIDEO_CAPTURE -> Manifest.permission.CAMERA
        else -> null
      }
      if (androidPerm != null &&
        ContextCompat.checkSelfPermission(this, androidPerm) == PackageManager.PERMISSION_GRANTED
      ) {
        allowed.add(res)
      }
    }
    if (allowed.isNotEmpty()) {
      req.grant(allowed.toTypedArray())
    } else {
      req.deny()
    }
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    mainWebView = webView
    webView.overScrollMode = View.OVER_SCROLL_NEVER
    webView.isVerticalScrollBarEnabled = false
    webView.isHorizontalScrollBarEnabled = false
    webView.isHapticFeedbackEnabled = true
    webView.settings.setSupportZoom(false)
    webView.settings.builtInZoomControls = false
    webView.settings.displayZoomControls = false
    webView.settings.textZoom = 100
    webView.settings.mediaPlaybackRequiresUserGesture = false
    webView.settings.mixedContentMode = WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE

    val baseClient = webView.webChromeClient
    webView.webChromeClient = object : WebChromeClient() {
      override fun onPermissionRequest(request: PermissionRequest?) {
        if (request == null) return
        val originHost = request.origin?.host
        if (originHost != "tauri.localhost" && originHost != "localhost") {
          request.deny()
          return
        }
        val allowResources = request.resources.filter {
          it == PermissionRequest.RESOURCE_AUDIO_CAPTURE ||
            it == PermissionRequest.RESOURCE_VIDEO_CAPTURE
        }
        if (allowResources.isEmpty()) {
          request.deny()
          return
        }
        val needed = mutableListOf<String>()
        for (res in allowResources) {
          when (res) {
            PermissionRequest.RESOURCE_AUDIO_CAPTURE -> needed.add(Manifest.permission.RECORD_AUDIO)
            PermissionRequest.RESOURCE_VIDEO_CAPTURE -> needed.add(Manifest.permission.CAMERA)
          }
        }
        val missing = needed.filter {
          ContextCompat.checkSelfPermission(this@MainActivity, it) != PackageManager.PERMISSION_GRANTED
        }
        if (missing.isEmpty()) {
          request.grant(allowResources.toTypedArray())
        } else {
          pendingPermissionRequest?.deny()
          pendingPermissionRequest = request
          ActivityCompat.requestPermissions(
            this@MainActivity,
            missing.toTypedArray(),
            MEDIA_PERMISSION_REQ_CODE,
          )
        }
      }

      override fun onPermissionRequestCanceled(request: PermissionRequest?) {
        if (pendingPermissionRequest === request) {
          pendingPermissionRequest = null
        }
        baseClient?.onPermissionRequestCanceled(request)
      }

      override fun onShowFileChooser(
        view: WebView?,
        filePathCallback: ValueCallback<Array<Uri>>?,
        fileChooserParams: FileChooserParams?,
      ): Boolean {
        return baseClient?.onShowFileChooser(view, filePathCallback, fileChooserParams)
          ?: super.onShowFileChooser(view, filePathCallback, fileChooserParams)
      }

      override fun onConsoleMessage(consoleMessage: ConsoleMessage?): Boolean {
        return baseClient?.onConsoleMessage(consoleMessage)
          ?: super.onConsoleMessage(consoleMessage)
      }

      override fun onProgressChanged(view: WebView?, newProgress: Int) {
        baseClient?.onProgressChanged(view, newProgress)
      }

      override fun onReceivedTitle(view: WebView?, title: String?) {
        baseClient?.onReceivedTitle(view, title)
      }

      override fun onGeolocationPermissionsShowPrompt(
        origin: String?,
        callback: GeolocationPermissions.Callback?,
      ) {
        if (baseClient != null) {
          baseClient.onGeolocationPermissionsShowPrompt(origin, callback)
        } else {
          super.onGeolocationPermissionsShowPrompt(origin, callback)
        }
      }

      override fun onJsAlert(
        view: WebView?,
        url: String?,
        message: String?,
        result: JsResult?,
      ): Boolean {
        return baseClient?.onJsAlert(view, url, message, result)
          ?: super.onJsAlert(view, url, message, result)
      }

      override fun onJsConfirm(
        view: WebView?,
        url: String?,
        message: String?,
        result: JsResult?,
      ): Boolean {
        return baseClient?.onJsConfirm(view, url, message, result)
          ?: super.onJsConfirm(view, url, message, result)
      }

      override fun onJsPrompt(
        view: WebView?,
        url: String?,
        message: String?,
        defaultValue: String?,
        result: JsPromptResult?,
      ): Boolean {
        return baseClient?.onJsPrompt(view, url, message, defaultValue, result)
          ?: super.onJsPrompt(view, url, message, defaultValue, result)
      }
    }

    if (BuildConfig.DEBUG) {
      WebView.setWebContentsDebuggingEnabled(true)
    }
    dispatchNativeInsets()
  }

  private fun cancelNotificationFromIntent(target: Intent?) {
    val nid = target?.getIntExtra("axon_cancel_notification_id", 0) ?: 0
    if (nid != 0) {
      runCatching { NotificationManagerCompat.from(this).cancel(nid) }
    }
  }
}
