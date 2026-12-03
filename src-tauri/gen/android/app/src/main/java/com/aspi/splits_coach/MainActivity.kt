package com.aspi.splits_coach

import android.content.Intent
import android.graphics.Color
import android.os.Bundle
import android.os.SystemClock
import android.util.Log
import android.view.View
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

  private external fun nativeHandleOAuthRedirect(url: String): Boolean

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    appWebView = webView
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
    forwardOAuthIntentIfPresent(intent, "onCreate")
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
  }

  private fun forwardOAuthIntentIfPresent(intent: Intent?, source: String) {
    val data = intent?.data ?: return
    val scheme = data.scheme ?: ""
    val path = data.path ?: ""
    if (!scheme.startsWith("com.googleusercontent.apps.") && path != "/oauth2redirect") {
      return
    }
    val rawUrl = data.toString()
    val redacted = rawUrl.replace(Regex("([?&]code=)[^&]*"), "$1<redacted>")
    Log.i("SplitsOAuth", "$source received OAuth redirect: $redacted")
    try {
      val delivered = nativeHandleOAuthRedirect(rawUrl)
      Log.i("SplitsOAuth", "$source JNI nativeHandleOAuthRedirect delivered=$delivered")
    } catch (t: Throwable) {
      Log.e("SplitsOAuth", "$source JNI nativeHandleOAuthRedirect failed: ${t.message}", t)
    }
  }
}
