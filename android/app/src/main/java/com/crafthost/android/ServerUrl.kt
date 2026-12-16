package com.crafthost.android

import android.net.Uri

object ServerUrl {
    const val PREFS = "crafthost_android"
    const val KEY_URL = "server_url"
    const val DEFAULT = "https://10.0.2.2:8443/"

    fun normalize(input: String): String? {
        var text = input.trim()
        if (text.isEmpty()) return null
        if (!text.contains("://")) text = "https://$text"
        val uri = Uri.parse(text)
        val scheme = uri.scheme?.lowercase()
        if (scheme != "https" && scheme != "http") return null
        val host = uri.host
        if (host.isNullOrBlank()) return null
        val formattedHost = if (host.contains(':') && !host.startsWith("[")) "[$host]" else host
        val port = if (uri.port != -1) ":${uri.port}" else ""
        val path = if (uri.encodedPath.isNullOrEmpty()) "/" else uri.encodedPath
        val query = uri.encodedQuery?.let { "?$it" } ?: ""
        return "$scheme://$formattedHost$port$path$query"
    }

    fun display(input: String): String {
        val uri = Uri.parse(input)
        val host = uri.host ?: return input
        val port = if (uri.port != -1) ":${uri.port}" else ""
        return "$host$port"
    }
}
