package com.axon.mobile

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Handler
import android.os.Looper

/**
 * 语音播报期间的媒体音频焦点代办。
 *
 * WebView 的 Web Audio 不向 Android 申请音频焦点（Chromium issue 429192），
 * 系统因此把硬件音量键路由到铃声流，播报时按音量键改不动媒体音量。
 * 宿主在播报前后代为申请/释放 USAGE_MEDIA + CONTENT_TYPE_MUSIC 的瞬时焦点，
 * 让系统知道「此刻在播媒体」；来电或其他媒体抢占时也按系统规则让出。
 *
 * 注意 content type 必须用 MUSIC：MagicOS 把 CONTENT_TYPE_SPEECH 归到通话音量，
 * 实测音量键会去调 STREAM_VOICE_CALL，媒体音量依旧调不动。
 *
 * 焦点只是给系统的「当前在播媒体」声明，真正的音频输出仍由 WebView 完成，
 * 因此这里不持有任何 AudioTrack，也不改变音量与音色。
 */
object AxonAudioFocus {
  private var request: AudioFocusRequest? = null

  @JvmStatic
  fun acquire(context: Context): Boolean {
    val manager = context.getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return false
    if (request != null) {
      return true
    }
    val attributes = AudioAttributes.Builder()
      .setUsage(AudioAttributes.USAGE_MEDIA)
      .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
      .build()
    val listener = AudioManager.OnAudioFocusChangeListener { _ -> }
    val candidate = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK)
      .setAudioAttributes(attributes)
      .setWillPauseWhenDucked(false)
      .setOnAudioFocusChangeListener(listener, Handler(Looper.getMainLooper()))
      .build()
    return try {
      val granted = manager.requestAudioFocus(candidate) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
      if (granted) {
        request = candidate
      }
      granted
    } catch (_: Throwable) {
      false
    }
  }

  @JvmStatic
  fun release(context: Context) {
    val manager = context.getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
    val current = request ?: return
    request = null
    try {
      manager.abandonAudioFocusRequest(current)
    } catch (_: Throwable) {
      // 释放失败不能影响播报收口。
    }
  }
}
