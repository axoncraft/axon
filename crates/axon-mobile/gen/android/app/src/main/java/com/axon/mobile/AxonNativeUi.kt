package com.axon.mobile

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.ContentValues
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.media.MediaScannerConnection
import android.location.Location
import android.location.LocationListener
import android.location.LocationManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.CancellationSignal
import android.os.Handler
import android.os.Looper
import android.os.Environment
import android.provider.MediaStore
import android.provider.Settings
import android.util.Log
import android.view.HapticFeedbackConstants
import android.widget.Toast
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.core.view.WindowInsetsControllerCompat
import org.json.JSONObject
import java.io.File
import java.lang.ref.WeakReference
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

object AxonNativeUi {
  data class NativeInsetsSnapshot(
    val safeTop: Float,
    val safeRight: Float,
    val safeBottom: Float,
    val safeLeft: Float,
    val imeBottom: Float,
    val gestureLeft: Float,
    val gestureRight: Float,
    val navMode: String,
    val rootWidth: Float,
    val rootHeight: Float,
  ) {
    fun toJsonObject(): JSONObject =
      JSONObject().apply {
        put("safeTop", safeTop.toDouble())
        put("safeRight", safeRight.toDouble())
        put("safeBottom", safeBottom.toDouble())
        put("safeLeft", safeLeft.toDouble())
        put("imeBottom", imeBottom.toDouble())
        put("gestureLeft", gestureLeft.toDouble())
        put("gestureRight", gestureRight.toDouble())
        put("navMode", navMode)
        put("rootWidth", rootWidth.toDouble())
        put("rootHeight", rootHeight.toDouble())
      }

    fun toJsonString(): String = toJsonObject().toString()
  }

  @Volatile
  private var cachedInsets: NativeInsetsSnapshot? = null

  @JvmStatic
  fun updateNativeInsets(snapshot: NativeInsetsSnapshot) {
    cachedInsets = snapshot
  }

  @JvmStatic
  fun latestNativeInsetsJson(): String? = cachedInsets?.toJsonString()

  @JvmStatic
  fun hasHardwareKeyboard(context: Context): Boolean {
    val config = context.resources.configuration
    return config.keyboard != Configuration.KEYBOARD_NOKEYS &&
      config.keyboard != Configuration.KEYBOARD_UNDEFINED &&
      config.hardKeyboardHidden == Configuration.HARDKEYBOARDHIDDEN_NO
  }

  @JvmStatic
  fun isGestureNavigation(context: Context): Boolean {
    val resId = context.resources.getIdentifier("config_navBarInteractionMode", "integer", "android")
    if (resId == 0) return false
    return try {
      context.resources.getInteger(resId) == 2
    } catch (_: Exception) {
      false
    }
  }

  @JvmStatic
  fun deviceCapabilities(context: Context): String {
    val insets = cachedInsets
    val navMode = insets?.navMode ?: if (isGestureNavigation(context)) "gesture" else "buttons"
    return JSONObject().apply {
      put("hasHardwareKeyboard", hasHardwareKeyboard(context))
      put("navMode", navMode)
      if (insets != null) {
        put("insets", insets.toJsonObject())
      } else {
        put("insets", JSONObject.NULL)
      }
    }.toString()
  }

  /**
   * 系统「设备名称」（设置 › 关于手机 › 设备名称）。
   *
   * 只读系统设置本身的取值，读不到时就返回 null，不拿 Build.MODEL 顶替：
   * 型号是独立的一项设备事实，由 Rust 侧单独采集。
   */
  @JvmStatic
  fun deviceName(context: Context): String? {
    return try {
      Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)
        ?.trim()
        ?.takeIf { it.isNotEmpty() }
    } catch (_: Exception) {
      null
    }
  }

  @JvmStatic
  fun setSystemBarsDark(context: Context?, dark: Boolean): Boolean {
    val activity = context as? Activity ?: return false
    if (activity.isFinishing || activity.isDestroyed) return false
    activity.runOnUiThread {
      if (activity.isFinishing || activity.isDestroyed) return@runOnUiThread
      val window = activity.window ?: return@runOnUiThread
      val controller = WindowInsetsControllerCompat(window, window.decorView)
      controller.isAppearanceLightStatusBars = !dark
      controller.isAppearanceLightNavigationBars = !dark
    }
    return true
  }

  @JvmStatic
  fun haptic(context: Context?, kind: String): Boolean {
    val activity = context as? Activity ?: return false
    if (activity.isFinishing || activity.isDestroyed) return false
    val code = when (kind) {
      "long_press" -> HapticFeedbackConstants.LONG_PRESS
      "confirm" -> HapticFeedbackConstants.VIRTUAL_KEY
      else -> HapticFeedbackConstants.KEYBOARD_TAP
    }
    activity.runOnUiThread {
      if (!activity.isFinishing && !activity.isDestroyed) {
        activity.window?.decorView?.performHapticFeedback(code)
      }
    }
    return true
  }

  @JvmStatic
  fun showToast(context: Context?, message: String) {
    val app = context ?: return
    Handler(Looper.getMainLooper()).post {
      Toast.makeText(app, message, Toast.LENGTH_SHORT).show()
    }
  }

  /** 把正文图片字节写入系统相册（Android 10+ 走 MediaStore，旧版走公共 Pictures 目录）。 */
  @JvmStatic
  fun saveImageToAlbum(context: Context?, bytes: ByteArray, name: String, mime: String): Boolean {
    val app = context ?: return false
    return try {
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        val values = ContentValues().apply {
          put(MediaStore.Images.Media.DISPLAY_NAME, name)
          put(MediaStore.Images.Media.MIME_TYPE, mime)
          put(MediaStore.Images.Media.RELATIVE_PATH, "${Environment.DIRECTORY_PICTURES}/Axon")
          put(MediaStore.Images.Media.IS_PENDING, 1)
        }
        val uri = app.contentResolver.insert(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, values)
          ?: return failToast(app, "保存图片失败：无法创建相册条目")
        try {
          app.contentResolver.openOutputStream(uri)?.use { it.write(bytes) }
            ?: return failToast(app, "保存图片失败：无法写入相册")
        } catch (error: Exception) {
          app.contentResolver.delete(uri, null, null)
          val reason = error.message ?: "未知错误"
          return failToast(app, "保存图片失败：$reason")
        }
        values.clear()
        values.put(MediaStore.Images.Media.IS_PENDING, 0)
        app.contentResolver.update(uri, values, null, null)
      } else {
        if (ContextCompat.checkSelfPermission(app, Manifest.permission.WRITE_EXTERNAL_STORAGE)
          != PackageManager.PERMISSION_GRANTED
        ) {
          return failToast(app, "请先授予存储权限后再保存图片")
        }
        val dir = File(
          Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_PICTURES),
          "Axon",
        )
        if (!dir.exists() && !dir.mkdirs()) {
          return failToast(app, "保存图片失败：无法创建相册目录")
        }
        val target = File(dir, name)
        target.writeBytes(bytes)
        MediaScannerConnection.scanFile(app, arrayOf(target.absolutePath), arrayOf(mime), null)
      }
      showToast(app, "已保存到相册")
      true
    } catch (error: Exception) {
      Log.e("AxonNativeUi", "saveImageToAlbum failed", error)
      val reason = error.message ?: "未知错误"
      failToast(app, "保存图片失败：$reason")
    }
  }

  private fun failToast(context: Context, message: String): Boolean {
    showToast(context, message)
    return false
  }

  @JvmStatic
  fun hasMicrophonePermission(context: Context): Boolean {
    return ContextCompat.checkSelfPermission(
      context,
      Manifest.permission.RECORD_AUDIO,
    ) == PackageManager.PERMISSION_GRANTED
  }

  @JvmStatic
  fun openAppSettings(context: Context): Boolean {
    return try {
      val intent = Intent(
        Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
        Uri.fromParts("package", context.packageName, null),
      ).apply {
        addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
      }
      context.startActivity(intent)
      true
    } catch (_: Exception) {
      false
    }
  }

  @JvmStatic
  fun canRequestPackageInstalls(context: Context): Boolean {
    return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      context.packageManager.canRequestPackageInstalls()
    } else {
      true
    }
  }

  @JvmStatic
  fun installApkStatus(context: Context, path: String): String {
    return try {
      val updatesRoot = File(context.cacheDir, "updates").canonicalFile
      val file = File(path).canonicalFile
      val inUpdatesDir = file.path.startsWith(updatesRoot.path + File.separator)
      if (!inUpdatesDir || !file.isFile || !file.name.lowercase().endsWith(".apk")) {
        return "missing_file"
      }
      // Android 8 起安装未知应用是逐应用的显式开关：没开时先把用户送到开关页，
      // 否则 startActivity 会被系统静默拒绝，界面只能报一句无从下手的失败。
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
        !context.packageManager.canRequestPackageInstalls()
      ) {
        val settings = Intent(
          Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
          Uri.fromParts("package", context.packageName, null),
        ).apply { addFlags(Intent.FLAG_ACTIVITY_NEW_TASK) }
        try {
          context.startActivity(settings)
        } catch (err: Exception) {
          Log.w("AxonNativeUi", "ACTION_MANAGE_UNKNOWN_APP_SOURCES unavailable, falling back", err)
          openAppSettings(context)
        }
        return "permission_required"
      }
      val uri = FileProvider.getUriForFile(
        context,
        "${context.packageName}.fileprovider",
        file,
      )
      val intent = Intent(Intent.ACTION_VIEW).apply {
        setDataAndType(uri, "application/vnd.android.package-archive")
        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
      }
      context.startActivity(intent)
      "launched"
    } catch (err: Exception) {
      Log.w("AxonNativeUi", "installApkStatus failed", err)
      "failed"
    }
  }

  @JvmStatic
  fun installApk(context: Context, path: String): Boolean {
    return installApkStatus(context, path) == "launched"
  }

  private fun <T> runOnMainThread(defaultValue: T, block: () -> T): T {
    val mainLooper = Looper.getMainLooper()
    if (Looper.myLooper() == mainLooper) {
      return try {
        block()
      } catch (err: Throwable) {
        Log.w("AxonNativeUi", "clipboard main-thread operation failed", err)
        defaultValue
      }
    }
    val latch = CountDownLatch(1)
    val resultRef = AtomicReference(defaultValue)
    val posted = Handler(mainLooper).post {
      try {
        resultRef.set(block())
      } catch (err: Throwable) {
        Log.w("AxonNativeUi", "clipboard posted operation failed", err)
      } finally {
        latch.countDown()
      }
    }
    if (!posted) return defaultValue
    return try {
      if (latch.await(2, TimeUnit.SECONDS)) resultRef.get() else defaultValue
    } catch (_: InterruptedException) {
      Thread.currentThread().interrupt()
      defaultValue
    }
  }

  @JvmStatic
  fun writeClipboardText(context: Context, text: String): Boolean {
    return runOnMainThread(false) {
      val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        ?: return@runOnMainThread false
      clipboard.setPrimaryClip(ClipData.newPlainText("axon", text))
      true
    }
  }

  @JvmStatic
  fun readClipboardText(context: Context): String? {
    return runOnMainThread<String?>(null) {
      val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        ?: return@runOnMainThread null
      val clip = clipboard.primaryClip ?: return@runOnMainThread ""
      if (clip.itemCount <= 0) return@runOnMainThread ""
      clip.getItemAt(0).coerceToText(context)?.toString() ?: ""
    }
  }

  const val LOCATION_PERMISSION_REQ_CODE = 4203
  private const val PERMISSION_PREFS = "axon.permissions"
  private const val KEY_LOCATION_ASKED = "location_asked"

  @Volatile
  private var activeActivityRef: WeakReference<Activity>? = null

  private val locationPermissionLock = Any()
  private var pendingLocationPermissionLatch: CountDownLatch? = null

  @JvmStatic
  fun setActiveActivity(activity: Activity) {
    activeActivityRef = WeakReference(activity)
  }

  @JvmStatic
  fun clearActiveActivity(activity: Activity) {
    if (activeActivityRef?.get() === activity) {
      activeActivityRef = null
    }
  }

  @JvmStatic
  fun onLocationPermissionResult() {
    synchronized(locationPermissionLock) {
      pendingLocationPermissionLatch?.countDown()
      pendingLocationPermissionLatch = null
    }
  }

  @JvmStatic
  fun hasLocationPermission(context: Context): Boolean {
    return ContextCompat.checkSelfPermission(
      context,
      Manifest.permission.ACCESS_FINE_LOCATION,
    ) == PackageManager.PERMISSION_GRANTED ||
      ContextCompat.checkSelfPermission(
        context,
        Manifest.permission.ACCESS_COARSE_LOCATION,
      ) == PackageManager.PERMISSION_GRANTED
  }

  @JvmStatic
  fun requestLocationPermissionBlocking(context: Context, timeoutMs: Long): Boolean {
    if (hasLocationPermission(context)) {
      return true
    }
    if (Looper.myLooper() == Looper.getMainLooper()) {
      return false
    }
    val activity = activeActivityRef?.get() ?: return false
    if (activity.isFinishing || activity.isDestroyed) {
      return false
    }
    val latch = CountDownLatch(1)
    synchronized(locationPermissionLock) {
      pendingLocationPermissionLatch?.countDown()
      pendingLocationPermissionLatch = latch
    }
    Handler(Looper.getMainLooper()).post {
      try {
        ActivityCompat.requestPermissions(
          activity,
          arrayOf(
            Manifest.permission.ACCESS_FINE_LOCATION,
            Manifest.permission.ACCESS_COARSE_LOCATION,
          ),
          LOCATION_PERMISSION_REQ_CODE,
        )
      } catch (_: Exception) {
        onLocationPermissionResult()
      }
    }
    try {
      latch.await(timeoutMs.coerceIn(1_000L, 60_000L), TimeUnit.MILLISECONDS)
    } catch (_: InterruptedException) {
      Thread.currentThread().interrupt()
    } finally {
      synchronized(locationPermissionLock) {
        if (pendingLocationPermissionLatch === latch) {
          pendingLocationPermissionLatch = null
        }
      }
    }
    return hasLocationPermission(context)
  }

  /**
   * 发消息路径专用一次性权限申请：仅在从未弹出过系统位置授权框时询问一次，
   * 拒绝后不再每次发消息反复打扰，用户可在设置页点击刷新重新触发。
   */
  @JvmStatic
  fun requestLocationPermissionOnceForSendBlocking(context: Context, timeoutMs: Long): Boolean {
    if (hasLocationPermission(context)) {
      return true
    }
    val prefs = context.getSharedPreferences(PERMISSION_PREFS, Context.MODE_PRIVATE)
    if (prefs.getBoolean(KEY_LOCATION_ASKED, false)) {
      return false
    }
    prefs.edit().putBoolean(KEY_LOCATION_ASKED, true).apply()
    return requestLocationPermissionBlocking(context, timeoutMs)
  }

  private fun locationSourceTag(provider: String?): String {
    return when (provider) {
      LocationManager.GPS_PROVIDER -> "satellite"
      LocationManager.NETWORK_PROVIDER -> "wifi"
      "fused" -> "fused"
      else -> "unknown"
    }
  }

  private fun locationToJson(location: Location): String {
    return JSONObject().apply {
      put("latitude", location.latitude)
      put("longitude", location.longitude)
      if (location.hasAccuracy() && location.accuracy.isFinite() && location.accuracy >= 0f) {
        put("accuracyMeters", location.accuracy.toDouble())
      }
      put("source", locationSourceTag(location.provider))
      put("capturedAtMs", if (location.time > 0L) location.time else System.currentTimeMillis())
    }.toString()
  }

  private fun isAcceptableCandidate(location: Location): Boolean {
    return location.provider == LocationManager.GPS_PROVIDER ||
      (location.hasAccuracy() && location.accuracy.isFinite() && location.accuracy <= 500f)
  }

  @SuppressLint("MissingPermission")
  @JvmStatic
  fun captureLocationJson(context: Context, timeoutMs: Long): String {
    if (!hasLocationPermission(context)) {
      return JSONObject().put("error", "permission_denied").toString()
    }
    val locationManager = context.getSystemService(Context.LOCATION_SERVICE) as? LocationManager
      ?: return JSONObject().put("error", "unavailable").toString()

    val candidates = mutableListOf<String>()
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      candidates.add(LocationManager.FUSED_PROVIDER)
    }
    candidates.add(LocationManager.GPS_PROVIDER)
    candidates.add(LocationManager.NETWORK_PROVIDER)

    val enabledProviders = candidates.filter { provider ->
      try {
        locationManager.isProviderEnabled(provider)
      } catch (_: Exception) {
        false
      }
    }
    if (enabledProviders.isEmpty()) {
      return JSONObject().put("error", "permission_denied").toString()
    }

    val now = System.currentTimeMillis()
    var bestCached: Location? = null
    for (provider in enabledProviders) {
      val cached = try {
        locationManager.getLastKnownLocation(provider)
      } catch (_: SecurityException) {
        null
      }
      if (cached != null) {
        val ageMs = now - cached.time
        val acc = if (cached.hasAccuracy()) cached.accuracy else 9999f
        if (ageMs in 0L..300_000L && acc <= 500f) {
          if (bestCached == null || acc < bestCached.accuracy) {
            bestCached = cached
          }
        }
      }
    }
    if (bestCached != null) {
      return locationToJson(bestCached)
    }

    val targetProviders = enabledProviders
    val latch = CountDownLatch(1)
    val captured = AtomicReference<Location?>(null)
    val fallback = AtomicReference<Location?>(null)
    val remaining = AtomicInteger(targetProviders.size)
    val clampedTimeout = timeoutMs.coerceIn(500L, 5000L)

    val onCandidate: (Location?) -> Unit = { loc ->
      if (loc != null && isAcceptableCandidate(loc)) {
        captured.compareAndSet(null, loc)
        latch.countDown()
      } else {
        if (loc != null) {
          fallback.compareAndSet(null, loc)
        }
        if (remaining.decrementAndGet() <= 0) {
          latch.countDown()
        }
      }
    }

    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
      val signals = mutableListOf<CancellationSignal>()
      for (provider in targetProviders) {
        val cancellation = CancellationSignal()
        signals.add(cancellation)
        try {
          locationManager.getCurrentLocation(
            provider,
            cancellation,
            ContextCompat.getMainExecutor(context),
          ) { loc ->
            onCandidate(loc)
          }
        } catch (err: Exception) {
          Log.w("AxonNativeUi", "getCurrentLocation failed for $provider", err)
          onCandidate(null)
        }
      }
      try {
        latch.await(clampedTimeout, TimeUnit.MILLISECONDS)
      } catch (_: InterruptedException) {
        Thread.currentThread().interrupt()
      }
      signals.forEach { it.cancel() }
    } else {
      val listeners = mutableListOf<LocationListener>()
      for (provider in targetProviders) {
        val listener = object : LocationListener {
          override fun onLocationChanged(location: Location) {
            onCandidate(location)
          }

          @Deprecated("Deprecated in API 29")
          override fun onStatusChanged(provider: String?, status: Int, extras: Bundle?) {}
          override fun onProviderEnabled(provider: String) {}
          override fun onProviderDisabled(provider: String) {}
        }
        listeners.add(listener)
        Handler(Looper.getMainLooper()).post {
          try {
            @Suppress("DEPRECATION")
            locationManager.requestSingleUpdate(provider, listener, Looper.getMainLooper())
          } catch (err: Exception) {
            Log.w("AxonNativeUi", "requestSingleUpdate failed for $provider", err)
            onCandidate(null)
          }
        }
      }
      try {
        latch.await(clampedTimeout, TimeUnit.MILLISECONDS)
      } catch (_: InterruptedException) {
        Thread.currentThread().interrupt()
      }
      Handler(Looper.getMainLooper()).post {
        for (listener in listeners) {
          try {
            locationManager.removeUpdates(listener)
          } catch (_: Exception) {
          }
        }
      }
    }

    val loc = captured.get() ?: fallback.get()
    return if (loc != null) {
      locationToJson(loc)
    } else {
      JSONObject().put("error", "timeout").toString()
    }
  }
}
