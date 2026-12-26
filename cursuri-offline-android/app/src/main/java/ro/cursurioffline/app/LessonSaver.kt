package ro.cursurioffline.app

import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.net.URL
import java.time.OffsetDateTime
import java.util.Base64

/** Lecția se deschide mai târziu, după programul creatorului. [on] e null dacă nu se cunoaște data. */
class LockedException(val on: OffsetDateTime?) : IOException("Lecție încă închisă")

/** Un fișier deja salvat în Download/Whop. */
data class Output(val name: String, val uri: String)

/** Descarcă tot ce ține de o lecție: fișiere, text cu linkuri, video. */
class LessonSaver(
    private val http: Http,
    private val tmp: File,
    private val publish: (File, String) -> Output,
    private val video: (String) -> Output,
) {
    /** Întoarce numele elementelor care nu au putut fi salvate. [load] e chemat din nou dacă linkul video expiră între timp. */
    fun run(name: String, load: () -> Lesson, saved: (Output) -> Unit): List<String> {
        val lesson = load()
        val failed = mutableListOf<String>()
        val names = LinkedHashSet<String>()
        val linked = LessonPage.linkedFiles(lesson.markdown).filter { u -> lesson.files.none { it.url == u } }.map { RemoteFile(null, it, null) }
        (lesson.files + linked).forEachIndexed { i, f ->
            val n = unique(name, f, names)
            val t = File(tmp, "fisier")
            try {
                http.toFile(f.url, t)
                if (isHtml(t) && !n.endsWith(".html") && !n.endsWith(".htm")) throw IOException("Pagină web în locul fișierului")
                saved(publish(t, n))
                names += n
            } catch (e: CancelledException) {
                throw e
            } catch (e: IOException) {
                // Un link din text rămâne oricum în pagină; un atașament lipsă trebuie semnalat.
                if (i < lesson.files.size) failed += n
            } finally {
                t.delete()
            }
        }
        if (!LessonPage.isEmpty(lesson)) {
            val t = File(tmp, "pagina")
            try {
                t.writeText(LessonPage.render(lesson, names.toList(), ::image))
                saved(publish(t, "$name.html"))
            } finally {
                t.delete()
            }
        }
        if (lesson.videoMissing) failed += "video"
        lesson.videoUrl?.let { u ->
            saved(try { video(u) } catch (e: ExpiredException) { video(load().videoUrl ?: throw e) })
        }
        return failed
    }

    private fun image(url: String): String? {
        val t = File(tmp, "imagine")
        return try {
            http.toFile(url, t)
            if (t.length() > MAX_IMAGE) null else t.readBytes().let { b -> imageType(b)?.let { "data:$it;base64," + Base64.getEncoder().encodeToString(b) } }
        } catch (e: CancelledException) {
            throw e
        } catch (e: IOException) {
            null
        } finally {
            t.delete()
        }
    }

    companion object {
        private const val MAX_IMAGE = 15_000_000L

        fun unique(lesson: String, f: RemoteFile, taken: Set<String>): String {
            val raw = f.name ?: runCatching { java.net.URLDecoder.decode(URL(f.url).path.substringAfterLast('/'), "UTF-8") }.getOrDefault("")
            val ext = raw.substringAfterLast('.', "").lowercase().takeIf { it.matches(Regex("[a-z0-9]{1,8}")) } ?: EXTENSIONS[f.mime]
            val stem = "$lesson - " + safeName(if (raw.contains('.')) raw.substringBeforeLast('.') else raw, "fisier")
            val tail = ext?.let { ".$it" }.orEmpty()
            return generateSequence(1) { it + 1 }.map { if (it == 1) stem + tail else "$stem ($it)$tail" }.first { it !in taken }
        }

        private val EXTENSIONS = mapOf(
            "application/pdf" to "pdf", "application/zip" to "zip", "image/png" to "png", "image/jpeg" to "jpg", "image/webp" to "webp",
            "audio/mpeg" to "mp3", "video/mp4" to "mp4", "text/plain" to "txt", "text/csv" to "csv",
        )

        private fun isHtml(f: File) = f.inputStream().use { i -> ByteArray(256).let { b -> String(b, 0, maxOf(0, i.read(b))) } }
            .trimStart('\uFEFF', ' ', '\n', '\r', '\t').lowercase().let { it.startsWith("<!doctype html") || it.startsWith("<html") }

        private fun imageType(b: ByteArray): String? {
            val head = String(b, 0, minOf(b.size, 256), Charsets.ISO_8859_1)
            return when {
                head.startsWith("\u0089PNG") -> "image/png"
                head.startsWith("\u00FF\u00D8\u00FF") -> "image/jpeg"
                head.startsWith("GIF8") -> "image/gif"
                head.startsWith("RIFF") && head.startsWith("WEBP", 8) -> "image/webp"
                head.contains("<svg") -> "image/svg+xml"
                else -> null
            }
        }
    }
}

/** De unde vine conținutul lecției: din API (după id) sau din pagina pe care a deschis-o utilizatorul. */
sealed interface LessonSource {
    data class Api(val id: String, val startedAt: String?) : LessonSource
    data class Page(val lesson: Lesson) : LessonSource

    fun toJson(): String = when (this) {
        is Api -> JSONObject().put("id", id).put("started", startedAt)
        is Page -> JSONObject().put("title", lesson.title).put("markdown", lesson.markdown)
            .put("files", JSONArray(lesson.files.map { JSONObject().put("name", it.name).put("url", it.url) }))
    }.toString()

    companion object {
        fun parse(json: String): LessonSource {
            val o = JSONObject(json)
            if (o.has("id")) return Api(o.getString("id"), o.optString("started").ifEmpty { null })
            val f = o.getJSONArray("files")
            val files = (0 until f.length()).map { f.getJSONObject(it) }.filter { it.getString("url").startsWith("https://") }
                .map { RemoteFile(it.optString("name").ifBlank { null }, it.getString("url"), null) }
            return Page(Lesson(o.getString("title"), o.getString("markdown"), files.distinctBy { it.url }))
        }
    }
}

/** Oprește descărcarea lecțiilor pe care creatorul le deschide abia mai târziu. */
fun Lesson.checkUnlocked(startedAt: String?, now: OffsetDateTime = OffsetDateTime.now()) {
    val days = unlockDays ?: return
    if (days <= 0) return
    val on = startedAt?.let { runCatching { OffsetDateTime.parse(it) }.getOrNull() }?.plusDays(days.toLong()) ?: throw LockedException(null)
    if (on.isAfter(now)) throw LockedException(on)
}
