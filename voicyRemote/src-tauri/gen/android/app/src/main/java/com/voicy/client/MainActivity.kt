package com.voicy.client

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.view.KeyEvent
import android.view.View
import android.webkit.WebSettings
import android.webkit.WebView
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  private var voicyBridge: VoicyBridge? = null
  private var webViewRef: WebView? = null
  private var lastImeVisible: Boolean? = null
  private var lastHeadsetEvt: String = ""
  private var lastHeadsetEvtMs: Long = 0L

  private fun dispatchHeadsetEvent(evt: String) {
    val now = System.currentTimeMillis()
    if (evt == lastHeadsetEvt && now - lastHeadsetEvtMs < 80L) return
    lastHeadsetEvt = evt
    lastHeadsetEvtMs = now
    webViewRef?.post {
      webViewRef?.evaluateJavascript("window.onHeadsetEvent && window.onHeadsetEvent('$evt');", null)
    }
  }

  private val testReceiver = object : BroadcastReceiver() {
    override fun onReceive(context: Context?, intent: Intent?) {
      handleIntentAction(intent)
    }
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge(
      statusBarStyle = SystemBarStyle.dark(Color.BLACK),
      navigationBarStyle = SystemBarStyle.dark(Color.BLACK)
    )
    super.onCreate(savedInstanceState)

    val contentView = findViewById<View>(android.R.id.content)
    window.decorView.setBackgroundColor(Color.BLACK)
    contentView.setBackgroundColor(Color.BLACK)
    ViewCompat.setOnApplyWindowInsetsListener(contentView) { view, windowInsets ->
      val bars = windowInsets.getInsets(
        WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
      )
      val ime = windowInsets.getInsets(WindowInsetsCompat.Type.ime())
      view.setPadding(
        bars.left,
        bars.top,
        bars.right,
        maxOf(bars.bottom, ime.bottom)
      )
      val imeVisible = windowInsets.isVisible(WindowInsetsCompat.Type.ime()) || ime.bottom > 0
      if (imeVisible != lastImeVisible) {
        lastImeVisible = imeVisible
        webViewRef?.post {
          webViewRef?.evaluateJavascript(
            "window.onVoicyImeChanged && window.onVoicyImeChanged($imeVisible, ${ime.bottom});",
            null
          )
        }
      }
      WindowInsetsCompat.CONSUMED
    }

    val filter = IntentFilter().apply {
      addAction("com.voicy.client.TTS")
      addAction("com.voicy.client.STOP_TTS")
      addAction("com.voicy.client.TOGGLE_MIC")
    }

    try {
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
        registerReceiver(testReceiver, filter, Context.RECEIVER_EXPORTED)
      } else {
        registerReceiver(testReceiver, filter)
      }
    } catch (e: Throwable) {
      e.printStackTrace()
    }
  }

  override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
    if ((keyCode == KeyEvent.KEYCODE_HEADSETHOOK ||
        keyCode == KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE ||
        keyCode == KeyEvent.KEYCODE_MEDIA_PLAY ||
        keyCode == KeyEvent.KEYCODE_MEDIA_PAUSE) &&
        (event == null || event.repeatCount == 0)
    ) {
      dispatchHeadsetEvent("down")
      return true
    }
    return super.onKeyDown(keyCode, event)
  }

  override fun onKeyUp(keyCode: Int, event: KeyEvent?): Boolean {
    if (keyCode == KeyEvent.KEYCODE_HEADSETHOOK ||
        keyCode == KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE ||
        keyCode == KeyEvent.KEYCODE_MEDIA_PLAY ||
        keyCode == KeyEvent.KEYCODE_MEDIA_PAUSE
    ) {
      dispatchHeadsetEvent("up")
      return true
    }
    return super.onKeyUp(keyCode, event)
  }

  override fun onBackPressed() {
    webViewRef?.evaluateJavascript("window.handleHardwareBack && window.handleHardwareBack();") { result ->
      if (result != null && result.contains("true")) {
        // Consumed by webview (closed settings)
      } else {
        super.onBackPressed()
      }
    }
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    handleIntentAction(intent)
  }

  private fun handleIntentAction(intent: Intent?) {
    val action = intent?.action ?: intent?.getStringExtra("action") ?: return
    Log.i("VoicyTest", "Handling intent/broadcast action: $action")
    when (action) {
      "com.voicy.client.TTS", "tts" -> {
        val text = intent?.getStringExtra("text") ?: "Voicy on-device speech test."
        val voice = intent?.getStringExtra("voice") ?: ""
        Log.i("VoicyTest", "Triggering TTS via ADB: voice=$voice text=\"$text\"")
        voicyBridge?.speakQueued("adb_${System.currentTimeMillis()}", text, text, voice, 100, 1.0f, 1.0f, true, false)
      }
      "com.voicy.client.STOP_TTS", "stop_tts" -> {
        Log.i("VoicyTest", "Stopping TTS via ADB")
        voicyBridge?.clearTtsQueue()
      }
      "com.voicy.client.TOGGLE_MIC", "toggle_mic" -> {
        dispatchHeadsetEvent("toggle")
      }
    }
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    webViewRef = webView
    webView.setBackgroundColor(Color.BLACK)
    ViewCompat.requestApplyInsets(findViewById(android.R.id.content))
    try {
      webView.settings.mixedContentMode = WebSettings.MIXED_CONTENT_ALWAYS_ALLOW
    } catch (e: Throwable) {
      e.printStackTrace()
    }
    voicyBridge = VoicyBridge(this, webView)
    webView.addJavascriptInterface(voicyBridge!!, "AndroidVoicy")
    VoicyBackgroundService.headsetCallback = { evt -> dispatchHeadsetEvent(evt) }
    VoicyBackgroundService.start(this)

    // Handle any intent extras passed at launch
    intent?.let { handleIntentAction(it) }
  }

  override fun onResume() {
    super.onResume()
    if (!VoicyBackgroundService.isRunning) {
      VoicyBackgroundService.start(this)
    }
  }

  override fun onPause() {
    super.onPause()
    if (!isFinishing && VoicyBackgroundService.isRunning) {
      webViewRef?.onResume()
      webViewRef?.resumeTimers()
    }
  }

  override fun onDestroy() {
    super.onDestroy()
    VoicyBackgroundService.headsetCallback = null
    if (isFinishing) {
      VoicyBackgroundService.stop(this)
    }
    voicyBridge?.destroy()
    try {
      unregisterReceiver(testReceiver)
    } catch (_: Throwable) {}
  }
}
