package ro.cursurioffline.app

import java.net.URI

data class Stream(val id: String, val url: String, val headers: Map<String, String>)

/** Recunoaște fluxurile HLS din cererile făcute de pagină. Nu caută și nu deschide nimic singur. */
object StreamDetector {
    private val KEEP = setOf("user-agent", "referer", "origin")

    fun detect(url: String, requestHeaders: Map<String, String>): Stream? {
        val uri = runCatching { URI(url) }.getOrNull() ?: return null
        val host = uri.host?.lowercase() ?: return null
        val path = uri.path ?: return null
        if (uri.scheme != "https" || !path.endsWith(".m3u8", ignoreCase = true)) return null
        val id = when {
            host == "stream.mux.com" -> "mux:" + path.trim('/').removeSuffix(".m3u8")
            // Mux: restul gazdelor servesc doar sub-playlisturi ale unui master deja văzut.
            host.endsWith(".mux.com") -> return null
            else -> "hls:$host$path"
        }
        return Stream(id, url, requestHeaders.filterKeys { it.lowercase() in KEEP })
    }
}
