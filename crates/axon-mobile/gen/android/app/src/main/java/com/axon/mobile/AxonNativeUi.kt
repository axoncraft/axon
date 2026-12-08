package com.axon.mobile

import android.Manifest
import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import android.view.HapticFeedbackConstants
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.core.view.WindowInsetsControllerCompat
import org.json.JSONObject
import java.io.File
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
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
}
