package ro.cursurioffline.app

import java.net.URI

/** Parser HLS (RFC 8216), limitat la ce trebuie pentru VOD necriptat. */
object Hls {
    data class Variant(val uri: String, val bandwidth: Long, val height: Int, val codecs: String?, val resolution: String?, val audioGroup: String?)
    data class Audio(val groupId: String, val uri: String?, val isDefault: Boolean)
    data class Range(val offset: Long, val length: Long)
    data class Part(val uri: String, val range: Range?)
    data class Segment(val part: Part, val duration: Double, val init: Part?, val discontinuity: Boolean)

    sealed interface Playlist { val encrypted: Boolean }
    data class Master(val variants: List<Variant>, val audio: List<Audio>, override val encrypted: Boolean) : Playlist
    data class Media(val segments: List<Segment>, val targetDuration: Int, val ended: Boolean, override val encrypted: Boolean) : Playlist {
        val duration get() = segments.sumOf { it.duration }
    }

    private val ATTR = Regex("""([A-Z0-9-]+)=("[^"]*"|[^",]*)""")

    fun attributes(s: String): Map<String, String> =
        ATTR.findAll(s).associate { it.groupValues[1] to it.groupValues[2].removeSurrounding("\"") }

    fun parse(text: String, baseUrl: String): Playlist {
        val lines = text.removePrefix("\uFEFF").lineSequence().map { it.trim() }.filter { it.isNotEmpty() }.toList()
        require(lines.firstOrNull()?.startsWith("#EXTM3U") == true) { "Răspunsul nu este un playlist HLS" }
        val base = URI(baseUrl)
        fun abs(u: String) = base.resolve(u).toString()

        val encrypted = lines.any {
            (it.startsWith("#EXT-X-KEY:") || it.startsWith("#EXT-X-SESSION-KEY:")) &&
                attributes(it.substringAfter(':'))["METHOD"] != "NONE"
        }
        return if (lines.any { it.startsWith("#EXT-X-STREAM-INF:") }) parseMaster(lines, encrypted, ::abs)
        else parseMedia(lines, encrypted, ::abs)
    }

    private fun parseMaster(lines: List<String>, encrypted: Boolean, abs: (String) -> String): Master {
        val variants = mutableListOf<Variant>()
        val audio = mutableListOf<Audio>()
        var pending: Map<String, String>? = null
        for (l in lines) when {
            l.startsWith("#EXT-X-STREAM-INF:") -> pending = attributes(l.substringAfter(':'))
            l.startsWith("#EXT-X-MEDIA:") -> attributes(l.substringAfter(':')).let { a ->
                if (a["TYPE"] == "AUDIO") audio += Audio(a["GROUP-ID"].orEmpty(), a["URI"]?.let(abs), a["DEFAULT"] == "YES")
            }
            l.startsWith("#") -> Unit
            else -> pending?.let { a ->
                val res = a["RESOLUTION"]
                variants += Variant(
                    abs(l), a["BANDWIDTH"]?.toLongOrNull() ?: 0,
                    res?.substringAfter('x')?.toIntOrNull() ?: 0, a["CODECS"], res, a["AUDIO"],
                )
                pending = null
            }
        }
        return Master(variants, audio, encrypted)
    }

    private fun parseMedia(lines: List<String>, encrypted: Boolean, abs: (String) -> String): Media {
        val segments = mutableListOf<Segment>()
        var duration = 0.0
        var target = 0
        var range: String? = null
        var init: Part? = null
        var gap = false
        val nextOffset = HashMap<String, Long>()

        fun toRange(spec: String, uri: String): Range {
            val len = spec.substringBefore('@').toLong()
            val off = spec.substringAfter('@', "").toLongOrNull() ?: nextOffset[uri] ?: 0L
            nextOffset[uri] = off + len
            return Range(off, len)
        }
        for (l in lines) when {
            l.startsWith("#EXTINF:") -> duration = l.substringAfter(':').substringBefore(',').toDoubleOrNull() ?: 0.0
            l.startsWith("#EXT-X-TARGETDURATION:") -> target = l.substringAfter(':').toDoubleOrNull()?.toInt() ?: 0
            l.startsWith("#EXT-X-BYTERANGE:") -> range = l.substringAfter(':')
            l.startsWith("#EXT-X-MAP:") -> attributes(l.substringAfter(':')).let { a ->
                val uri = abs(a.getValue("URI"))
                init = Part(uri, a["BYTERANGE"]?.let { toRange(it, uri) })
            }
            l == "#EXT-X-DISCONTINUITY" -> gap = true
            l.startsWith("#") -> Unit
            else -> {
                val uri = abs(l)
                segments += Segment(Part(uri, range?.let { toRange(it, uri) }), duration, init, gap)
                range = null; gap = false
            }
        }
        return Media(segments, target, lines.contains("#EXT-X-ENDLIST"), encrypted)
    }

    /** Cea mai bună variantă care nu depășește [maxHeight] (0 = fără limită); altfel cea mai mică disponibilă. */
    fun pick(master: Master, maxHeight: Int): Variant {
        require(master.variants.isNotEmpty()) { "Playlist fără variante video" }
        val order = compareBy<Variant>({ it.height }, { it.bandwidth })
        val fitting = master.variants.filter { maxHeight == 0 || it.height <= maxHeight }
        return if (fitting.isNotEmpty()) fitting.maxWith(order) else master.variants.minWith(order)
    }
}
