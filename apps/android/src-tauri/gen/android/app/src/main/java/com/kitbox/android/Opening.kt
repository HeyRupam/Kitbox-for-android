package com.kitbox.android

import android.content.Context
import android.content.Intent
import android.util.Log
import java.io.File

/**
 * "Open this tool", staged where Rust can pick it up.
 *
 * This is the other half of what replaces the Windows clipboard key. That
 * was Ctrl+Alt+K: a picture already in the clipboard went in and a compressed
 * file came out, without the app ever appearing. Android has no equivalent
 * and will not grow one - there are no global hotkeys, and an app has not
 * been allowed to read the clipboard in the background since Android 10. So
 * the idea is kept and the mechanism is not: a Quick Settings tile and three
 * long-press shortcuts on the launcher icon, each of which opens Kitbox
 * already on the right screen. It saves the two taps that the key saved,
 * which was always the point of it.
 *
 * The handover copies [Incoming]: a file in the cache that Kotlin writes and
 * Rust reads. A shortcut starts the activity, so the intent is read long
 * before there is a page to tell. Unlike a share there is nothing to stage
 * but a name, so it is one line of text rather than a manifest.
 *
 * Which tool is chosen by the intent's action rather than an extra, because
 * a static shortcut in `shortcuts.xml` can set an action and cannot reliably
 * set extras.
 */
object Opening {

    const val ACTION_COMPRESS_IMAGE = "com.kitbox.android.OPEN_COMPRESS_IMAGE"
    const val ACTION_COMPRESS_PDF = "com.kitbox.android.OPEN_COMPRESS_PDF"
    const val ACTION_SCAN = "com.kitbox.android.OPEN_SCAN"

    /** Where Rust looks. Not JSON, because it holds one name. */
    private const val FILE = "opening"

    private const val TAG = "KitboxOpening"

    /**
     * The only tools a shortcut may ask for, and their ids in the interface.
     *
     * A map rather than a free string, because `MainActivity` is exported:
     * any app on the phone can start it with any action it likes. Nothing
     * outside this list can be named, and the page checks the name it gets
     * against its own tiles regardless.
     */
    private val TOOLS = mapOf(
        ACTION_COMPRESS_IMAGE to "image-compress",
        ACTION_COMPRESS_PDF to "pdf-compress",
        ACTION_SCAN to "pdf-scan",
    )

    /** An intent that opens Kitbox on the tool [action] names. */
    @JvmStatic
    fun intentFor(context: Context, action: String): Intent =
        Intent(action)
            .setClassName(context.packageName, MainActivity::class.java.name)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)

    /** Note which tool was asked for, if this intent asked for one. */
    @JvmStatic
    fun stage(context: Context, intent: Intent?) {
        val tool = TOOLS[intent?.action ?: return] ?: return
        try {
            File(context.cacheDir, FILE).writeText(tool)
            Log.i(TAG, "opening $tool")
        } catch (e: Exception) {
            // Losing a shortcut means the app opens on its home screen, which
            // is where it would have opened anyway. Not worth failing for.
            Log.w(TAG, "could not note the tool: ${e.message}")
        }
    }
}
