package com.crafthost.android

object LocalHosts {
    /// Self-signed certificates are accepted only for local or private hosts.
    /// Public host names and public IP addresses never get this exception.
    fun isLocalHost(host: String?): Boolean {
        if (host == null) return false
        var value = host.trim().lowercase().trimEnd('.')
        if (value.isEmpty()) return false
        if (value.startsWith("[") && value.endsWith("]")) value = value.substring(1, value.length - 1)
        if (value == "localhost" || value == "127.0.0.1" || value == "::1") return true
        if (value.endsWith(".localhost") || value.endsWith(".local")) return true

        parseIpv4(value)?.let { (a, b) ->
            return a == 10 ||
                a == 127 ||
                (a == 172 && b in 16..31) ||
                (a == 192 && b == 168) ||
                (a == 169 && b == 254)
        }

        if (value.contains(':')) {
            val address = value.substringBefore('%')
            val first = address.substringBefore(':')
            val firstGroup = first.toIntOrNull(16) ?: return false
            if ((firstGroup and 0xfe00) == 0xfc00) return true
            if ((firstGroup and 0xffc0) == 0xfe80) return true
        }
        return false
    }

    private fun parseIpv4(host: String): Pair<Int, Int>? {
        val parts = host.split('.')
        if (parts.size != 4) return null
        val numbers = parts.map { part ->
            if (part.isEmpty() || part.length > 3 || !part.all { it.isDigit() }) return null
            val number = part.toIntOrNull() ?: return null
            if (number !in 0..255) return null
            number
        }
        return Pair(numbers[0], numbers[1])
    }
}
