package ro.cursurioffline.app

import java.io.File
import java.io.IOException
import java.io.InterruptedIOException
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.ExecutionException
import java.util.concurrent.ExecutorCompletionService
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

class ExpiredException : IOException("Link expirat")
class EncryptedException : IOException("Flux criptat")
class LiveException : IOException("Flux live")
class NoSpaceException(val neededMb: Long) : IOException("Spațiu insuficient")
class CancelledException : IOException("Anulat")

/** Aduce un flux HLS VOD în [dir] ca playlist local. Segmentele complete se păstrează, deci poate fi reluat. */
class HlsDownloader(
    private val headers: Map<String, String>,
    private val cookies: (String) -> String? = { null },
    private val cancelled: AtomicBoolean = AtomicBoolean(false),
    private val threads: Int = 4,
    private val retryDelayMs: Long = 1500,
) {
    private class Track(val name: String, val media: Hls.Media)
    private class Job(val part: Hls.Part, val file: File)

    /** Întoarce playlistul local, gata de împachetat în MP4. */
    fun download(url: String, dir: File, maxHeight: Int, onProgress: (Int) -> Unit): File {
        val root = playlist(url)
        val tracks = mutableListOf<Track>()
        var streamInf: String? = null
        var bandwidth = 0L
        if (root is Hls.Master) {
            val v = Hls.pick(root, maxHeight)
            bandwidth = v.bandwidth
            tracks += Track("v", media(v.uri))
            val group = root.audio.filter { it.groupId == v.audioGroup && it.uri != null }
            (group.firstOrNull { it.isDefault } ?: group.firstOrNull())?.let { tracks += Track("a", media(it.uri!!)) }
            streamInf = buildString {
                if (tracks.size > 1) append("#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"a\",DEFAULT=YES,AUTOSELECT=YES,URI=\"a.m3u8\"\n")
                append("#EXT-X-STREAM-INF:BANDWIDTH=${v.bandwidth}")
                v.codecs?.let { append(",CODECS=\"$it\"") }
                v.resolution?.let { append(",RESOLUTION=$it") }
                if (tracks.size > 1) append(",AUDIO=\"a\"")
                append("\nv.m3u8\n")
            }
        } else {
            tracks += Track("v", check(root as Hls.Media))
        }

        // Alt flux sau altă calitate decât data trecută: segmentele vechi nu se mai potrivesc.
        val plan = tracks.joinToString("|") { "${it.name}:${it.media.segments.size}:${it.media.duration}" } + "|$bandwidth"
        val planFile = File(dir, "plan")
        if (!planFile.exists() || planFile.readText() != plan) {
            dir.deleteRecursively()
            dir.mkdirs()
            planFile.writeText(plan)
        }

        val jobs = mutableListOf<Job>()
        for (t in tracks) File(dir, "${t.name}.m3u8").writeText(localPlaylist(t, dir, jobs))
        File(dir, "master.m3u8").writeText("#EXTM3U\n" + (streamInf ?: "#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n"))

        val missing = jobs.filter { !it.file.exists() }
        // Segmentele + MP4-ul rezultat stau simultan pe disc.
        val total = (tracks.maxOf { it.media.duration } * bandwidth / 8).toLong()
        val needed = total * 2 - jobs.sumOf { it.file.length() }
        if (needed > dir.usableSpace) throw NoSpaceException(needed / 1_000_000 + 1)

        fetchAll(missing, jobs.size, onProgress)
        return File(dir, "master.m3u8")
    }

    private fun localPlaylist(t: Track, dir: File, jobs: MutableList<Job>): String = buildString {
        append("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:${t.media.targetDuration}\n#EXT-X-PLAYLIST-TYPE:VOD\n")
        val inits = LinkedHashMap<Hls.Part, String>()
        var current: Hls.Part? = null
        t.media.segments.forEachIndexed { i, s ->
            if (s.discontinuity) append("#EXT-X-DISCONTINUITY\n")
            s.init?.let { init ->
                val name = inits.getOrPut(init) {
                    "${t.name}_init${inits.size}.mp4".also { jobs += Job(init, File(dir, it)) }
                }
                if (init != current) append("#EXT-X-MAP:URI=\"$name\"\n")
                current = init
            }
            val ext = if (s.init != null) "m4s" else URL(s.part.uri).path.substringAfterLast('.', "").lowercase()
                .takeIf { it in setOf("ts", "aac", "mp4", "m4s", "mp3") } ?: "ts"
            val name = "%s_%05d.%s".format(java.util.Locale.ROOT, t.name, i, ext)
            jobs += Job(s.part, File(dir, name))
            append("#EXTINF:${s.duration},\n$name\n")
        }
        append("#EXT-X-ENDLIST\n")
    }

    private fun fetchAll(missing: List<Job>, total: Int, onProgress: (Int) -> Unit) {
        val pool = Executors.newFixedThreadPool(threads)
        try {
            val done = ExecutorCompletionService<Unit>(pool)
            missing.forEach { j -> done.submit { fetch(j) } }
            var n = total - missing.size
            onProgress(n * 100 / total)
            repeat(missing.size) {
                try { done.take().get() } catch (e: ExecutionException) { throw e.cause ?: e }
                onProgress(++n * 100 / total)
            }
        } finally {
            pool.shutdownNow()
            pool.awaitTermination(30, java.util.concurrent.TimeUnit.SECONDS)
        }
    }

    private fun fetch(job: Job) {
        val tmp = File(job.file.path + ".part")
        request(job.part.uri, job.part.range) { c ->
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
                    }
                }
                val expected = job.part.range?.length ?: c.contentLengthLong
                if (expected >= 0 && count != expected) throw IOException("Segment incomplet")
            }
        }
        if (!tmp.renameTo(job.file)) throw IOException("Nu pot scrie ${job.file.name}")
    }

    fun playlist(url: String): Hls.Playlist {
        val (text, finalUrl) = request(url, null) { it.inputStream.bufferedReader().readText() to it.url.toString() }
        val p = Hls.parse(text, finalUrl)
        if (p.encrypted) throw EncryptedException()
        return p
    }

    private fun media(url: String) = check(playlist(url) as? Hls.Media ?: throw IOException("Playlist neașteptat"))

    private fun check(m: Hls.Media): Hls.Media {
        if (!m.ended) throw LiveException()
        if (m.segments.isEmpty()) throw IOException("Playlist gol")
        return m
    }

    private fun <T> request(url: String, range: Hls.Range?, read: (HttpURLConnection) -> T): T {
        var last: IOException? = null
        repeat(ATTEMPTS) { attempt ->
            if (cancelled.get()) throw CancelledException()
            if (attempt > 0) try { Thread.sleep(retryDelayMs * attempt) } catch (e: InterruptedException) { throw CancelledException() }
            val c = URL(url).openConnection() as HttpURLConnection
            try {
                c.connectTimeout = 15_000
                c.readTimeout = 30_000
                headers.forEach { (k, v) -> c.setRequestProperty(k, v) }
                cookies(url)?.let { c.setRequestProperty("Cookie", it) }
                range?.let { c.setRequestProperty("Range", "bytes=${it.offset}-${it.offset + it.length - 1}") }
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
                c.disconnect()
            }
        }
        throw last ?: IOException("Eroare de rețea")
    }

    private companion object { const val ATTEMPTS = 4 }
}

class FatalHttpException(code: Int) : IOException("HTTP $code")
