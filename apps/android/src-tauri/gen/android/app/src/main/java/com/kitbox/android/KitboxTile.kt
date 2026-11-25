package com.kitbox.android

import android.app.PendingIntent
import android.os.Build
import android.service.quicksettings.TileService

/**
 * Kitbox in the Quick Settings panel: pull down, tap, compress a photo.
 *
 * The nearest Android has to the Windows app's Ctrl+Alt+K, and the reason
 * [Opening] exists. It cannot do what the key did - nothing may read the
 * clipboard from the background here - so it opens the app on the compress
 * screen instead, which is the rest of what the key was for.
 *
 * The tile has to be added by hand once, from the panel's own edit screen.
 * Android gives an app no way to put one there, which is the right rule.
 */
class KitboxTile : TileService() {

    override fun onClick() {
        super.onClick()
        val intent = Opening.intentFor(this, Opening.ACTION_COMPRESS_IMAGE)

        // `startActivityAndCollapse(Intent)` was deprecated in 34 and throws
        // there; the PendingIntent overload does not exist before it. Both
        // are needed, because minSdk is 29.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startActivityAndCollapse(
                PendingIntent.getActivity(
                    this,
                    0,
                    intent,
                    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
                ),
            )
        } else {
            @Suppress("DEPRECATION")
            startActivityAndCollapse(intent)
        }
    }
}
