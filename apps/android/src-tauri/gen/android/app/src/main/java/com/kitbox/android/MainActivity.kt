package com.kitbox.android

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
    super.onCreate(savedInstanceState)
  }
}
