package com.axon.mobile

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.view.View
import android.webkit.ConsoleMessage
import android.webkit.GeolocationPermissions
import android.webkit.JsPromptResult
import android.webkit.JsResult
import android.webkit.PermissionRequest
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  private var mainWebView: WebView? = null
  private var pendingPermissionRequest: PermissionRequest? = null
  /** 最近一次系统栏安全区的注入脚本；页面加载完成后需要重放一次。 */
  private var safeAreaScript: String? = null

  companion object {
    private const val MEDIA_PERMISSION_REQ_CODE = 4201
    private const val NOTIFICATION_PERMISSION_REQ_CODE = 4202
    private const val PERMISSION_PREFS = "axon.permissions"
    private const val KEY_NOTIFICATION_ASKED = "notification_asked"
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    findViewById<View>(android.R.id.content)?.let { root ->
      ViewCompat.setOnApplyWindowInsetsListener(root) { view, insets ->
        val bars = insets.getInsets(
          WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout(),
        )
        // 安全区只由 Web 层消费：原生不占位，否则会和前端 `--safe-*` 叠加成双份空白。
        // 但 WebView 不会把系统栏高度填进 env(safe-area-inset-*)，那个值在 WebView 里
        // 恒为 0，所以这里把真实 insets 注入成 CSS 变量，由 tokens.css 的 --safe-* 使用。
        view.setPadding(0, 0, 0, 0)
        safeAreaScript = buildSafeAreaScript(bars)
        applySafeAreaToWeb()
        insets
      }
    }
    AxonDeepLinkBridge.record(intent?.dataString)
    AxonShareBridge.record(this, intent)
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

  /**
   * 把系统栏安全区转成 CSS 变量注入页面。
   *
   * 像素单位必须换算成 CSS px：`Insets` 给的是物理像素，而 CSS 里要的是逻辑像素，
   * 直接用会在 2x / 3x 屏上放大两三倍。
   */
  private fun buildSafeAreaScript(bars: Insets): String {
    val density = resources.displayMetrics.density.takeIf { it > 0f } ?: 1f
    fun css(value: Int): String = String.format(java.util.Locale.US, "%.2f", value / density)
    return "(function(){var s=document.documentElement.style;" +
      "s.setProperty('--safe-top','" + css(bars.top) + "px');" +
      "s.setProperty('--safe-bottom','" + css(bars.bottom) + "px');" +
      "s.setProperty('--safe-left','" + css(bars.left) + "px');" +
      "s.setProperty('--safe-right','" + css(bars.right) + "px');" +
      "})()"
  }

  /** WebView 就绪后应用最近一次安全区；页面尚未加载时静默跳过，等 onPageFinished 重放。 */
  private fun applySafeAreaToWeb() {
    val script = safeAreaScript ?: return
    mainWebView?.evaluateJavascript(script, null)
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
    AxonDeepLinkBridge.record(intent.dataString)
    AxonShareBridge.record(this, intent)
    mainWebView?.evaluateJavascript(
      "(function(){ if (window.__axonOnNewIntent) { window.__axonOnNewIntent(); } })()",
      null,
    )
  }

  override fun onDestroy() {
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

    // WebView 刚创建时页面还是 about:blank，先注入一次；页面加载完由 onPageFinished 重放。
    applySafeAreaToWeb()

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
        // 页面每次加载或重载都会重置 inline style，进度到 100 时重放一次安全区注入。
        if (newProgress >= 100) {
          applySafeAreaToWeb()
        }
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
  }
}
