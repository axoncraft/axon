package com.axon.mobile

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.OpenableColumns
import android.util.Base64
import java.io.ByteArrayOutputStream
import java.util.concurrent.Callable
import java.util.concurrent.Executors
import java.util.concurrent.Future
import java.util.concurrent.TimeUnit
import org.json.JSONObject

object AxonShareBridge {
  private const val MAX_SHARED_BYTES = 10 * 1024 * 1024
  private const val PENDING_WAIT_TIMEOUT_MS = 4_000L

  private val ioExecutor = Executors.newSingleThreadExecutor { runnable ->
    Thread(runnable, "axon-share-io").apply { isDaemon = true }
  }
  private val mainHandler = Handler(Looper.getMainLooper())

  @Volatile
  private var pendingPayload: String? = null
  private var pendingFuture: Future<String?>? = null
  private var recordGeneration: Long = 0L

  @JvmStatic
  @JvmOverloads
  fun record(context: Context, intent: Intent?, onReady: (() -> Unit)? = null) {
    if (intent == null || intent.action != Intent.ACTION_SEND) {
      return
    }
    val type = intent.type ?: ""
    val streamUri = extractStreamUri(intent)
    if (
      streamUri == null &&
      (type.startsWith("text/") || type == "application/json" || intent.hasExtra(Intent.EXTRA_TEXT))
    ) {
      val sharedText = intent.getStringExtra(Intent.EXTRA_TEXT)?.trim().orEmpty()
      val subject = intent.getStringExtra(Intent.EXTRA_SUBJECT)?.trim().orEmpty()
      val combined = when {
        subject.isNotEmpty() && sharedText.isNotEmpty() -> "$subject\n$sharedText"
        sharedText.isNotEmpty() -> sharedText
        else -> subject
      }
      if (combined.isNotEmpty()) {
        val obj = JSONObject()
        obj.put("kind", "text")
        obj.put("text", combined)
        synchronized(this) {
          recordGeneration += 1L
          pendingFuture?.cancel(true)
          pendingFuture = null
          pendingPayload = obj.toString()
        }
        onReady?.invoke()
      }
      return
    }
    if (streamUri != null) {
      // 文件与图片读取（最高 10 MB + Base64 编码）移出主线程，避免冷启或切回前台时阻塞 UI 帧率。
      val appContext = context.applicationContext
      val generation: Long
      synchronized(this) {
        recordGeneration += 1L
        generation = recordGeneration
        pendingFuture?.cancel(true)
        pendingPayload = null
        pendingFuture = ioExecutor.submit(Callable<String?> {
          val payload = buildStreamPayload(appContext, streamUri, type)
          var shouldNotify = false
          synchronized(this@AxonShareBridge) {
            if (recordGeneration == generation) {
              pendingPayload = payload
              pendingFuture = null
              shouldNotify = payload != null
            }
          }
          if (shouldNotify && onReady != null) {
            mainHandler.post { onReady.invoke() }
          }
          payload
        })
      }
    }
  }

  @JvmStatic
  fun takePending(): String? {
    val inflight: Future<String?>?
    synchronized(this) {
      val immediate = pendingPayload
      if (immediate != null) {
        pendingPayload = null
        return immediate
      }
      inflight = pendingFuture
    }
    if (inflight != null) {
      runCatching { inflight.get(PENDING_WAIT_TIMEOUT_MS, TimeUnit.MILLISECONDS) }
      synchronized(this) {
        val value = pendingPayload
        pendingPayload = null
        return value
      }
    }
    return null
  }

  private fun buildStreamPayload(context: Context, streamUri: Uri, type: String): String? {
    val readResult = readBoundedBytes(context, streamUri)
    if (readResult is ReadResult.TooLarge) {
      val obj = JSONObject()
      obj.put("kind", "error")
      obj.put("text", "分享文件超过 10 MB 上限，无法直接暂存为附件")
      return obj.toString()
    }
    val bytes = (readResult as? ReadResult.Ok)?.bytes ?: return null
    val isImage = type.startsWith("image/")
    val defaultName = when {
      isImage -> "shared-image.png"
      type == "application/pdf" -> "shared-document.pdf"
      type == "application/json" -> "shared-data.json"
      type.startsWith("text/") -> "shared-text.txt"
      else -> "shared-file.bin"
    }
    val name = resolveDisplayName(context, streamUri) ?: defaultName
    val obj = JSONObject()
    obj.put("kind", if (isImage) "image" else "file")
    obj.put("name", name)
    obj.put("dataBase64", Base64.encodeToString(bytes, Base64.NO_WRAP))
    return obj.toString()
  }

  private fun extractStreamUri(intent: Intent): Uri? {
    return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
      intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
    } else {
      @Suppress("DEPRECATION")
      intent.getParcelableExtra(Intent.EXTRA_STREAM)
    }
  }

  private sealed class ReadResult {
    data class Ok(val bytes: ByteArray) : ReadResult()
    data object TooLarge : ReadResult()
    data object EmptyOrFailed : ReadResult()
  }

  private fun readBoundedBytes(context: Context, uri: Uri): ReadResult {
    return try {
      context.contentResolver.openInputStream(uri)?.use { stream ->
        val out = ByteArrayOutputStream()
        val buf = ByteArray(8192)
        var total = 0
        while (true) {
          val read = stream.read(buf)
          if (read <= 0) break
          total += read
          if (total > MAX_SHARED_BYTES) {
            return ReadResult.TooLarge
          }
          out.write(buf, 0, read)
        }
        val raw = out.toByteArray()
        if (raw.isEmpty()) ReadResult.EmptyOrFailed else ReadResult.Ok(raw)
      } ?: ReadResult.EmptyOrFailed
    } catch (_: Exception) {
      ReadResult.EmptyOrFailed
    }
  }

  private fun resolveDisplayName(context: Context, uri: Uri): String? {
    return try {
      context.contentResolver.query(
        uri,
        arrayOf(OpenableColumns.DISPLAY_NAME),
        null,
        null,
        null,
      )?.use { cursor ->
        if (cursor.moveToFirst()) {
          val col = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
          if (col >= 0) cursor.getString(col)?.trim()?.takeIf { it.isNotEmpty() } else null
        } else {
          null
        }
      }
    } catch (_: Exception) {
      null
    }
  }
}
