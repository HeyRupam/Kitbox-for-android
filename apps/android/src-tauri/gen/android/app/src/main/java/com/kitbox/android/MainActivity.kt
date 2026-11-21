package com.kitbox.android

import android.content.Intent
import android.os.Bundle
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    // Debug builds expose the webview to Chrome DevTools over an abstract
    // socket, which is the only way to read a console message or evaluate
    // anything inside the page on a device. It is static and applies to every
    // WebView created after it, so it has to run before super.onCreate builds
    // Tauri's own.
    //
    // Guarded by the manifest's debuggable flag rather than a build-type
    // check, so a release APK can never ship with it on.
    if (0 != (applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE)) {
      WebView.setWebContentsDebuggingEnabled(true)
    }

    enableEdgeToEdge()

    // Read before the webview exists, because a share is one of the ways this
    // activity gets started: by the time the page can be told anything, the
    // intent that opened it has already been handled. Staged to disk instead,
    // where it waits for the page to ask.
    Incoming.stage(this, intent)

    super.onCreate(savedInstanceState)
  }

  /**
   * A share arriving while Kitbox is already open.
   *
   * The activity is `singleTask`, so this is where the second and every later
   * share lands. The page re-reads the staging area whenever it comes back to
   * the foreground, which is immediately after this.
   */
  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    Incoming.stage(this, intent)
  }
}
