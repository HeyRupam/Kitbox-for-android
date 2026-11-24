package com.kitbox.android

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities

/**
 * Whether using the connection is going to cost somebody something.
 *
 * Kitbox downloads exactly two things, both of them models, and the larger is
 * seventy megabytes. Over wifi that is nothing; over mobile data it is a real
 * part of a month's allowance, and finding out afterwards is the wrong order.
 * So the screen that offers the download asks this first and says which it is.
 *
 * Only reported, never enforced: it is the person's connection and their
 * decision. `ACCESS_NETWORK_STATE` is a normal permission, so nothing is
 * asked of them to answer the question.
 */
object Network {
    @JvmStatic
    fun cost(context: Context): String {
        val manager =
            context.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
                ?: return "unknown"
        val active = manager.activeNetwork ?: return "offline"
        val caps = manager.getNetworkCapabilities(active) ?: return "unknown"
        if (!caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) return "offline"

        // NOT_METERED is the capability Android actually models: a metered
        // wifi hotspot counts as metered, and an unmetered mobile plan does
        // not, which is the right answer in both cases and not what guessing
        // from the transport type would give.
        return if (caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)) {
            "unmetered"
        } else {
            "metered"
        }
    }
}
