package com.aspi.splits_coach

import android.content.Intent
import android.graphics.Color
import android.os.Bundle
import android.os.SystemClock
import android.util.Log
import android.view.View
import android.webkit.JavascriptInterface
import android.webkit.WebView
import android.widget.Toast
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  private var appWebView: WebView? = null
  private var lastBackPressMs: Long = 0L
  private var pendingOpenToday: Boolean = false

  private external fun nativeHandleOAuthRedirect(url: String): Boolean

  private inner class AndroidNotificationBridge {
    @JavascriptInterface
    fun postTest(title: String, body: String) {
      MorningReadinessWorker.postNotification(applicationContext, title, body)
    }

    @JavascriptInterface
    fun setEnabled(enabled: Boolean) {
      if (enabled) {
        MorningReadinessWorker.ensureChannel(applicationContext)
        MorningReadinessWorker.schedulePeriodic(applicationContext)
      } else {
        MorningReadinessWorker.cancelScheduled(applicationContext)
      }
    }
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    appWebView = webView
    webView.addJavascriptInterface(AndroidNotificationBridge(), "SplitsAndroidNotifications")
    dispatchOpenTodayIfReady()
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)

    window.decorView.setBackgroundColor(Color.parseColor("#0B1118"))
    val insetsController = WindowCompat.getInsetsController(window, window.decorView)
    insetsController.isAppearanceLightStatusBars = false
    insetsController.isAppearanceLightNavigationBars = false

    val contentView = findViewById<View>(android.R.id.content)
    contentView?.let { root ->
      ViewCompat.setOnApplyWindowInsetsListener(root) { v, windowInsets ->
        val insets = windowInsets.getInsets(
          WindowInsetsCompat.Type.systemBars() or
            WindowInsetsCompat.Type.displayCutout() or
            WindowInsetsCompat.Type.ime()
        )
        v.setPadding(insets.left, insets.top, insets.right, insets.bottom)
        WindowInsetsCompat.CONSUMED
      }
      ViewCompat.requestApplyInsets(root)
    }

    onBackPressedDispatcher.addCallback(
      this,
      object : OnBackPressedCallback(true) {
        override fun handleOnBackPressed() {
          val wv = appWebView
          if (wv == null) {
            handleRootBackPress()
            return
          }
          wv.evaluateJavascript(
            "(function(){try{return typeof window.__splitsHandleBack==='function'?window.__splitsHandleBack():'root';}catch(e){return 'root';}})()"
          ) { result ->
            val verdict = result?.trim()?.trim('"')
            if (verdict != "consumed") {
              handleRootBackPress()
            }
          }
        }
      }
    )
    MorningReadinessWorker.ensureChannel(this)
    MorningReadinessWorker.schedulePeriodic(this)
    forwardOAuthIntentIfPresent(intent, "onCreate")
    handleNotificationIntentIfPresent(intent)
  }

  private fun handleRootBackPress() {
    val now = SystemClock.elapsedRealtime()
    if (lastBackPressMs != 0L && now - lastBackPressMs <= 2000L) {
      finish()
    } else {
      lastBackPressMs = now
      Toast.makeText(this, "Swipe back again to exit", Toast.LENGTH_SHORT).show()
    }
  }

  override fun onDestroy() {
    appWebView = null
    super.onDestroy()
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    forwardOAuthIntentIfPresent(intent, "onNewIntent")
    handleNotificationIntentIfPresent(intent)
  }

  private fun handleNotificationIntentIfPresent(intent: Intent?) {
    if (intent?.getStringExtra(MorningReadinessWorker.EXTRA_OPEN_TAB) == "today") {
      intent.removeExtra(MorningReadinessWorker.EXTRA_OPEN_TAB)
      pendingOpenToday = true
      dispatchOpenTodayIfReady()
    }
  }

  private fun dispatchOpenTodayIfReady() {
    if (!pendingOpenToday) return
    val wv = appWebView ?: return
    pendingOpenToday = false
    runOnUiThread {
      wv.evaluateJavascript(
        "(function(){try{if(typeof window.__splitsOpenToday==='function'){window.__splitsOpenToday();return 'ok';}}catch(e){}return 'pending';})()"
      ) { result ->
        if (result?.trim()?.trim('"') != "ok") {
          pendingOpenToday = true
        }
      }
    }
  }

  companion object {
    private const val RELEASE_OAUTH_SCHEME =
      "com.googleusercontent.apps.973226741772-5he1o4j3fbmanaqe2p1bkfl9qhcrocl0"
    private const val DEBUG_OAUTH_SCHEME =
      "com.googleusercontent.apps.973226741772-je4f4t8eq7ietfc2m8dtq1e8spj76nub"
  }

  private fun forwardOAuthIntentIfPresent(intent: Intent?, source: String) {
    val data = intent?.data ?: return
    val scheme = data.scheme ?: ""
    val path = data.path ?: ""
    val allowedSchemes = if (BuildConfig.DEBUG) {
      setOf(RELEASE_OAUTH_SCHEME, DEBUG_OAUTH_SCHEME)
    } else {
      setOf(RELEASE_OAUTH_SCHEME)
    }
    if (scheme !in allowedSchemes || path != "/oauth2redirect") {
      return
    }
    val rawUrl = data.toString()
    val redacted = rawUrl.replace(Regex("([?&](?:code|state)=)[^&]*"), "$1<redacted>")
    Log.i("SplitsOAuth", "$source received OAuth redirect: $redacted")
    try {
      val delivered = nativeHandleOAuthRedirect(rawUrl)
      Log.i("SplitsOAuth", "$source JNI nativeHandleOAuthRedirect delivered=$delivered")
    } catch (t: Throwable) {
      Log.e("SplitsOAuth", "$source JNI nativeHandleOAuthRedirect failed: ${t.message}", t)
    }
  }
}
