package com.kitbox.android

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.OpenableColumns
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * Files arriving from another app, staged where Rust can pick them up.
 *
 * This is the half of the share sheet that replaces the Explorer context
 * menu, and on a phone it is the more important half: the photo is already in
 * Gallery or the scan already in the scanner app, and "share to Kitbox" is
 * where the work starts. The right-click menu could only ever be reached from
 * a folder, which is not where anything on a phone is.
 *
 * The handover is a directory and a manifest rather than a call into Rust,
 * for two reasons. A share can start the app, so the intent is read before
 * there is a webview to tell - the manifest waits, exactly as the Windows
 * shell's `LAST_RUN` did. And it keeps the direction of calls one-way:
 * Kotlin writes, Rust reads, and neither needs a handle on the other.
 */
object Incoming {
    /** The staging directory, inside the cache so Android can reclaim it. */
    private const val DIR = "incoming"

    /** What Rust looks for. Written last, so it is never read half-built. */
    private const val MANIFEST = "incoming.json"

    /** A share of more than this many files is a mistake, not a request. */
    private const val MOST_FILES = 64

    /**
     * The same ceiling the Rust side puts on one file. Copying happens on the
     * main thread - the activity is starting anyway, and a background copy
     * would need a way to tell the page it had finished, which is more
     * machinery than the saving is worth - so it must stay bounded.
     */
    private const val MOST_BYTES = 150L * 1000L * 1000L

    @JvmStatic
    fun stage(context: Context, intent: Intent?) {
        val uris = urisFrom(intent)
        if (uris.isEmpty()) return

        val dir = File(context.cacheDir, DIR)
        val manifest = File(context.cacheDir, MANIFEST)

        // An earlier share that was never collected - the app was killed
        // before the page asked for it - is abandoned rather than merged in.
        // Whatever was just shared is what the person meant.
        manifest.delete()
        dir.deleteRecursively()
        dir.mkdirs()

        val staged = JSONArray()
        var total = 0L
        for ((index, uri) in uris.take(MOST_FILES).withIndex()) {
            try {
                val (name, size) = describe(context, uri, index)

                // Asked before copying rather than measured after. A file
                // that is too big to work on is also too big to write into
                // the cache and then delete, and the sender knows its size.
                if (size != null && total + size > MOST_BYTES) {
                    Log.w(TAG, "$name would take the share past $MOST_BYTES bytes; stopping here")
                    break
                }

                // Prefixed, because two apps can share two different files
                // that are both called image.jpg.
                val file = File(dir, "$index-$name")
                val written = context.contentResolver.openInputStream(uri)?.use { input ->
                    file.outputStream().use { output -> input.copyTo(output) }
                } ?: continue

                total += written
                if (total > MOST_BYTES) {
                    // The sender did not say, or said wrong. Dropped whole
                    // rather than left half-staged, because a truncated file
                    // that looks complete is the worse failure.
                    Log.w(TAG, "a share of more than $MOST_BYTES bytes was cut short")
                    file.delete()
                    break
                }

                staged.put(
                    JSONObject().apply {
                        put("name", name)
                        put("path", file.absolutePath)
                    },
                )
            } catch (e: Exception) {
                // One unreadable URI should not lose the rest of the batch.
                // A content provider that has already revoked its grant is
                // the usual cause and there is nothing to be done about it.
                Log.w(TAG, "a shared file could not be read: ${e.message}")
            }
        }

        if (staged.length() == 0) {
            dir.deleteRecursively()
            return
        }
        manifest.writeText(staged.toString())
        Log.i(TAG, "staged ${staged.length()} shared file(s)")
    }

    /**
     * What was shared, whichever way it arrived.
     *
     * `SEND` is one file, `SEND_MULTIPLE` several, and `VIEW` is a file
     * manager or mail client opening a document with this app. All three end
     * in the same place.
     */
    private fun urisFrom(intent: Intent?): List<Uri> {
        if (intent == null) return emptyList()
        return when (intent.action) {
            Intent.ACTION_SEND ->
                listOfNotNull(intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM))

            Intent.ACTION_SEND_MULTIPLE ->
                intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM).orEmpty()

            Intent.ACTION_VIEW -> listOfNotNull(intent.data)

            else -> emptyList()
        }
    }

    /**
     * What the sending app says the file is called and how big it is.
     *
     * Both worth asking for rather than working out: a `content://` path is
     * usually an opaque id with no name in it, and the name is what every
     * screen shows and what the output is named after. The size comes from
     * the same single query, so asking costs nothing extra.
     *
     * A null size means the provider would not say, which is allowed; the
     * copy is bounded as it runs instead.
     */
    private fun describe(context: Context, uri: Uri, index: Int): Pair<String, Long?> {
        val fallback = "shared-${index + 1}"
        if (uri.scheme == "file") {
            val file = uri.path?.let { File(it) }
            return Pair(uri.lastPathSegment ?: fallback, file?.length())
        }
        return try {
            context.contentResolver
                .query(
                    uri,
                    arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE),
                    null,
                    null,
                    null,
                )
                ?.use { row ->
                    if (!row.moveToFirst()) return@use Pair(fallback, null)
                    val name = if (row.isNull(0)) fallback else row.getString(0)
                    val size = if (row.isNull(1)) null else row.getLong(1)
                    Pair(name, size)
                } ?: Pair(fallback, null)
        } catch (e: Exception) {
            Pair(fallback, null)
        }
    }

    private const val TAG = "KitboxIncoming"
}
