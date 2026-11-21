package com.kitbox.android

import android.content.ClipData
import android.content.Context
import android.content.Intent
import androidx.core.content.FileProvider
import java.io.File

/**
 * The share sheet, which is this platform's answer to "Show in folder".
 *
 * On Windows a finished file lands in Pictures\Kitbox and the button opens
 * Explorer there. A phone has no such place: scoped storage means the app's
 * output lives in its own private directory, which no file manager will show.
 * The share sheet is not a workaround for that - it is the better arrangement,
 * because what someone wants after compressing a photo is to put it into the
 * form, the chat or the mail they were already heading for.
 *
 * Rust calls [shareFile] over JNI when a result card's Share button is
 * pressed. Everything Android-shaped stays on this side of that one call.
 */
object Sharing {
    /** Where a copy is put so the FileProvider is allowed to hand it out. */
    private const val STAGE = "shared"

    /**
     * How long a staged copy is kept.
     *
     * Not deleted on the next share, because some receiving apps read the URI
     * lazily - a mail client may not open the attachment until the message is
     * sent. An hour is longer than any of them take and short enough that the
     * cache does not grow without bound; Android empties it under pressure in
     * any case.
     */
    private const val KEEP_MS = 60L * 60L * 1000L

    @JvmStatic
    fun shareFile(context: Context, path: String) {
        val source = File(path)
        require(source.isFile) { "there is no file at $path" }

        val stage = File(context.cacheDir, STAGE)
        stage.mkdirs()
        sweep(stage)

        // Results are written into the app's data directory, which the
        // FileProvider is deliberately not configured to serve: the history
        // database and its blobs live there too, and a provider that could
        // hand out one of those is a provider that could hand out all of them.
        // Copying into cacheDir, which the provider does serve, is what makes
        // this one file - and only this file - reachable.
        val staged = File(stage, source.name)
        source.copyTo(staged, overwrite = true)

        val uri = FileProvider.getUriForFile(
            context,
            context.packageName + ".fileprovider",
            staged,
        )

        val send = Intent(Intent.ACTION_SEND).apply {
            type = mimeFor(source.name)
            putExtra(Intent.EXTRA_STREAM, uri)
            // The extra alone grants the app that is eventually chosen, but
            // not the chooser itself, which wants to read the file to draw a
            // thumbnail of what is about to be sent - without this it logs a
            // permission denial and shows a blank where the picture should
            // be. The clip is what the grant actually travels on.
            clipData = ClipData.newUri(context.contentResolver, source.name, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }

        val chooser = Intent.createChooser(send, null).apply {
            // Rust calls this from a worker thread holding the application
            // context rather than the activity, and an activity started from
            // one needs a task of its own. The read grant is repeated on the
            // chooser because older versions pass it on to the target from
            // here, not from the wrapped intent.
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }

        context.startActivity(chooser)
    }

    private fun sweep(stage: File) {
        val cutoff = System.currentTimeMillis() - KEEP_MS
        stage.listFiles()?.forEach { if (it.lastModified() < cutoff) it.delete() }
    }

    /**
     * The type by extension, because the name is what we have.
     *
     * Guessed rather than looked up: `MimeTypeMap` misses `jxl` and friends,
     * and every extension here is one this app itself wrote.
     */
    fun mimeFor(name: String): String = when (name.substringAfterLast('.', "").lowercase()) {
        "pdf" -> "application/pdf"
        "png" -> "image/png"
        "webp" -> "image/webp"
        "gif" -> "image/gif"
        "bmp" -> "image/bmp"
        "tif", "tiff" -> "image/tiff"
        "avif" -> "image/avif"
        "md" -> "text/markdown"
        "txt" -> "text/plain"
        "jpg", "jpeg" -> "image/jpeg"
        else -> "application/octet-stream"
    }
}
