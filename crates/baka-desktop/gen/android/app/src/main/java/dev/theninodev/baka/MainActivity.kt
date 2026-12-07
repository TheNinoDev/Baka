package dev.theninodev.baka

import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.provider.MediaStore
import android.view.View
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import java.io.File

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    // Debug packages expose the WebView DevTools socket so the emulator smoke
    // test can read the live page target. Chromium reads the flag when the
    // WebView is constructed, so it must run before super.onCreate().
    if (BuildConfig.DEBUG) {
      WebView.setWebContentsDebuggingEnabled(true)
    }

    // The workspace is dark, so both bars get light icons over a transparent
    // background that the page paints under.
    enableEdgeToEdge(
      statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
      navigationBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
    )
    super.onCreate(savedInstanceState)

    // The webview fills the activity. Pad its content frame by the system-bar,
    // cutout and keyboard insets so no control hides under a bar or the IME.
    val content = findViewById<View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      val bars = insets.getInsets(
        WindowInsetsCompat.Type.systemBars() or
          WindowInsetsCompat.Type.displayCutout() or
          WindowInsetsCompat.Type.ime()
      )
      view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      insets
    }
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    // The workspace exports through Blob downloads, which Android WebView has
    // no download manager for. The bridge writes the export to Downloads.
    webView.addJavascriptInterface(BakaExports(this), "BakaAndroid")
  }
}

/**
 * Receives the workspace exports from the page and writes them to the public
 * Downloads collection. No storage permission is required: an app may always
 * add a file it owns through MediaStore, and the API 24..28 fallback uses the
 * app-specific external directory.
 */
class BakaExports(private val context: Context) {
  @JavascriptInterface
  fun save(name: String, mime: String, text: String): Boolean {
    return try {
      val fileName = name
        .replace(Regex("[^A-Za-z0-9._-]"), "_")
        .take(160)
        .ifEmpty { "baka-export.txt" }
      val bytes = text.toByteArray(Charsets.UTF_8)
      val type = mime.ifBlank { "application/octet-stream" }

      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        val values = ContentValues().apply {
          put(MediaStore.Downloads.DISPLAY_NAME, fileName)
          put(MediaStore.Downloads.MIME_TYPE, type)
          put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/BAKA")
          put(MediaStore.Downloads.IS_PENDING, 1)
        }
        val resolver = context.contentResolver
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: return false
        resolver.openOutputStream(uri)?.use { it.write(bytes) } ?: return false
        values.clear()
        values.put(MediaStore.Downloads.IS_PENDING, 0)
        resolver.update(uri, values, null, null)
      } else {
        val base = context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: context.filesDir
        val directory = File(base, "BAKA")
        directory.mkdirs()
        File(directory, fileName).writeBytes(bytes)
      }
      true
    } catch (error: Exception) {
      false
    }
  }

  /**
   * Open a validated workspace link in the system browser. The page calls this
   * only for a pastefy.app paste or a prefilled GitHub issue, never during
   * reconstruction. The return value says whether a browser could be started;
   * the page falls back to a copyable link when it is false.
   */
  @JavascriptInterface
  fun open(url: String): Boolean {
    val parsed = try {
      Uri.parse(url)
    } catch (error: Exception) {
      return false
    }
    if (parsed.scheme != "https" || (parsed.host != "github.com" && parsed.host != "pastefy.app")) {
      return false
    }
    return try {
      context.startActivity(
        Intent(Intent.ACTION_VIEW, parsed).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
      )
      true
    } catch (error: Exception) {
      // No browser is installed; the link stays visible in the share dialog.
      false
    }
  }
}
