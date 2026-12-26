package ro.cursurioffline.app

import java.io.File
import java.io.IOException
import java.io.InterruptedIOException
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.atomic.AtomicBoolean

class ExpiredException : IOException("Link expirat")
class CancelledException : IOException("Anulat")
class FatalHttpException(code: Int) : IOException("HTTP $code")

/** GET cu reîncercări și anulare. Redirecționările sunt urmate manual, ca un cookie să nu ajungă la alt domeniu. */
class Http(
    private val headers: Map<String, String> = emptyMap(),
    private val cookies: (String) -> String? = { null },
    private val cancelled: AtomicBoolean = AtomicBoolean(false),
    private val retryDelayMs: Long = 1500,
) {
    fun <T> get(url: String, range: Hls.Range? = null, read: (HttpURLConnection) -> T): T {
        var last: IOException? = null
        repeat(ATTEMPTS) { attempt ->
            if (cancelled.get()) throw CancelledException()
            if (attempt > 0) try { Thread.sleep(retryDelayMs * attempt) } catch (e: InterruptedException) { throw CancelledException() }
            var c: HttpURLConnection? = null
            try {
                c = open(url, range)
                val code = c.responseCode
                when {
                    code == 401 || code == 403 || code == 410 -> throw ExpiredException()
                    code == (if (range == null) 200 else 206) -> return read(c)
                    code == 429 || code >= 500 -> last = IOException("HTTP $code")
                    else -> throw FatalHttpException(code)
                }
            } catch (e: IOException) {
                if (e is ExpiredException || e is CancelledException || e is FatalHttpException) throw e
                if (e is InterruptedIOException && Thread.currentThread().isInterrupted) throw CancelledException()
                last = e
            } finally {
                c?.disconnect()
            }
        }
        throw last ?: IOException("Eroare de rețea")
    }

    private fun open(start: String, range: Hls.Range?): HttpURLConnection {
        var url = URL(start)
        repeat(6) {
            val c = url.openConnection() as HttpURLConnection
            c.instanceFollowRedirects = false
            c.connectTimeout = 15_000
            c.readTimeout = 30_000
            headers.forEach { (k, v) -> c.setRequestProperty(k, v) }
            cookies(url.toString())?.let { c.setRequestProperty("Cookie", it) }
            range?.let { c.setRequestProperty("Range", "bytes=${it.offset}-${it.offset + it.length - 1}") }
            if (c.responseCode !in setOf(301, 302, 303, 307, 308)) return c
            val next = URL(url, c.getHeaderField("Location") ?: throw IOException("Redirecționare fără adresă"))
            c.disconnect()
            if (url.protocol == "https" && next.protocol != "https") throw IOException("Redirecționare nesigură")
            url = next
        }
        throw IOException("Prea multe redirecționări")
    }

    /** Scrie prin fișier temporar: [file] există doar complet. */
    fun toFile(url: String, file: File, range: Hls.Range? = null, onBytes: (Long, Long) -> Unit = { _, _ -> }) {
        val tmp = File(file.path + ".part")
        get(url, range) { c ->
            val expected = range?.length ?: c.contentLengthLong
            tmp.outputStream().use { out ->
                val buf = ByteArray(64 * 1024)
                var count = 0L
                c.inputStream.use { input ->
                    while (true) {
                        if (cancelled.get()) throw CancelledException()
                        val r = input.read(buf)
                        if (r < 0) break
                        out.write(buf, 0, r)
                        count += r
                        onBytes(count, expected)
                    }
                }
                if (expected >= 0 && count != expected) throw IOException("Fișier incomplet")
            }
        }
        if (!tmp.renameTo(file)) throw IOException("Nu pot scrie ${file.name}")
    }

    private companion object { const val ATTEMPTS = 4 }
}
