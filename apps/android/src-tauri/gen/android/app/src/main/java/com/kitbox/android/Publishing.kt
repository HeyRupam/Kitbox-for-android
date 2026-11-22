package com.kitbox.android

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.provider.MediaStore
import android.util.Log
import java.io.File

/**
 * Putting a finished file where the rest of the phone can see it.
 *
 * On Windows a result lands in Pictures\Kitbox and that is the end of it:
 * Explorer, the file picker in a browser, and every other app read the same
 * folder. Scoped storage took that away. An app writes into its own directory,
 * which nothing else can open, so without this a compressed photo exists only
 * inside Kitbox - it is not in Gallery, it is not in Files, and the honest
 * answer to "where did it go?" is "nowhere you can reach".
 *
 * MediaStore is how a file is handed to the system instead of hidden from it.
 * Inserting a row and writing through the resolver needs no storage permission
 * at all on API 29 and up, because the app owns what it creates - which is why
 * minSdk is 29 and not lower, where this would have meant asking for access to
 * the whole of shared storage to deliver one file.
 *
 * The share sheet stays: this is where the file *is*, and that is where it
 * *goes*. Having one is not a reason to skip the other.
 */
object Publishing {
    /** The folder, under Pictures or Download depending on what the file is. */
    private const val FOLDER = "Kitbox"

    private const val TAG = "KitboxPublishing"

    /**
     * Copy a finished file into shared storage.
     *
     * Returns the name MediaStore settled on, which is not always the name
     * asked for - it adds its own suffix when something of that name is
     * already there. The caller says what it was given rather than what it
     * asked for, which is the same promise the desktop keeps by never
     * overwriting.
     *
     * Returns null when the file could not be published. That is reported and
     * then dropped: the work itself succeeded, the result is still in history
     * and still shareable, and failing a conversion because a copy could not
     * be filed would be the wrong trade.
     */
    @JvmStatic
    fun publish(context: Context, path: String): String? {
        val source = File(path)
        if (!source.isFile) {
            Log.w(TAG, "there is nothing at $path to publish")
            return null
        }

        val mime = Sharing.mimeFor(source.name)
        val images = mime.startsWith("image/")

        // Pictures for anything Gallery should show, Download for documents.
        // A PDF in Pictures would be invisible to Gallery and odd in Files;
        // a JPEG in Download would be the other way round.
        val collection =
            if (images) {
                MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
            } else {
                MediaStore.Downloads.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
            }
        val folder = if (images) "Pictures/$FOLDER" else "Download/$FOLDER"

        val row = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, source.name)
            put(MediaStore.MediaColumns.MIME_TYPE, mime)
            put(MediaStore.MediaColumns.RELATIVE_PATH, folder)
            // Hidden from other apps until the bytes are all there. Without
            // this a gallery scanning at the wrong moment shows a half-written
            // picture, which reads as Kitbox having corrupted it.
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }

        var uri: Uri? = null
        return try {
            uri = context.contentResolver.insert(collection, row)
                ?: throw IllegalStateException("MediaStore would not take the file")

            context.contentResolver.openOutputStream(uri)?.use { out ->
                source.inputStream().use { input -> input.copyTo(out) }
            } ?: throw IllegalStateException("MediaStore gave nothing to write to")

            context.contentResolver.update(
                uri,
                ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) },
                null,
                null,
            )

            val settled = nameOf(context, uri) ?: source.name
            Log.i(TAG, "published $settled to $folder")
            settled
        } catch (e: Exception) {
            // A row with no bytes behind it would sit in Gallery as a broken
            // thumbnail for ever, so take it back out.
            uri?.let { runCatching { context.contentResolver.delete(it, null, null) } }
            Log.w(TAG, "could not publish ${source.name}: ${e.message}")
            null
        }
    }

    /** The name MediaStore ended up giving the row. */
    private fun nameOf(context: Context, uri: Uri): String? =
        context.contentResolver
            .query(uri, arrayOf(MediaStore.MediaColumns.DISPLAY_NAME), null, null, null)
            ?.use { row ->
                if (row.moveToFirst() && !row.isNull(0)) row.getString(0) else null
            }
}
