package ro.cursurioffline.app

import java.io.File
import java.io.IOException
import java.net.URL
import java.util.concurrent.ExecutionException
import java.util.concurrent.ExecutorCompletionService
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

class EncryptedException : IOException("Flux criptat")
class LiveException : IOException("Flux live")
class NoSpaceException(val neededMb: Long) : IOException("Spațiu insuficient")

/** Aduce un flux HLS VOD în [dir] ca playlist local. Segmentele complete se păstrează, deci poate fi reluat. */
class HlsDownloader(
    headers: Map<String, String>,
    cookies: (String) -> String? = { null },
    cancelled: AtomicBoolean = AtomicBoolean(false),
    private val threads: Int = 4,
    retryDelayMs: Long = 1500,
) {
    private val http = Http(headers, cookies, cancelled, retryDelayMs)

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
            missing.forEach { j -> done.submit { http.toFile(j.part.uri, j.file, j.part.range) } }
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

    fun playlist(url: String): Hls.Playlist {
        val (text, finalUrl) = http.get(url) { it.inputStream.bufferedReader().readText() to it.url.toString() }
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
}
