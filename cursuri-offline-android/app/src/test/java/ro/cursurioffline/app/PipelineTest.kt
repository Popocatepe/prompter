package ro.cursurioffline.app

import android.os.Looper
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okio.Buffer
import org.junit.After
import org.junit.Assert.*
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.io.File
import java.util.concurrent.CopyOnWriteArrayList

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = android.app.Application::class)
class PipelineTest {
    @get:Rule val tmp = TemporaryFolder()
    private val server = MockWebServer()
    private val hits = CopyOnWriteArrayList<RecordedRequest>()
    @Volatile private var override: (String) -> MockResponse? = { null }

    @Before fun up() {
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                hits += request
                val path = request.path!!.substringBefore('?')
                override(path)?.let { return it }
                val body = javaClass.getResource(path)?.readBytes() ?: return MockResponse().setResponseCode(404)
                return MockResponse().setBody(Buffer().write(body))
            }
        }
        server.start()
    }
    @After fun down() = server.shutdown()

    private fun downloader() = HlsDownloader(mapOf("Referer" to "https://whop.com/"), { "k=v" }, retryDelayMs = 1)
    private fun url(p: String) = server.url(p).toString()

    private fun remux(playlist: File, name: String) {
        val out = File("build/remux-out").apply { mkdirs() }.resolve(name).apply { delete() }
        var ended = false
        var error: Exception? = null
        Remuxer(RuntimeEnvironment.getApplication()).start(playlist, out, Looper.getMainLooper()) { error = it; ended = true }
        val limit = System.currentTimeMillis() + 60_000
        while (!ended && System.currentTimeMillis() < limit) { shadowOf(Looper.getMainLooper()).idleFor(java.time.Duration.ofMillis(10)); Thread.sleep(2) }
        error?.let { throw it }
        assertTrue("conversia nu s-a terminat", ended)
        assertTrue(out.length() > 10_000)
    }

    @Test fun separateAudioTsBecomesMp4() {
        val seen = mutableListOf<Int>()
        val p = downloader().download(url("/ts/master.m3u8"), tmp.newFolder(), 720) { seen += it }
        assertEquals(100, seen.last())
        assertTrue(hits.all { it.getHeader("Referer") == "https://whop.com/" && it.getHeader("Cookie") == "k=v" })
        remux(p, "ts.mp4")
    }

    @Test fun fmp4BecomesMp4() = remux(downloader().download(url("/fmp4/master.m3u8"), tmp.newFolder(), 0) {}, "fmp4.mp4")

    @Test fun resumesWithoutRefetchingAndRetriesServerErrors() {
        val dir = tmp.newFolder()
        override = { if (it == "/ts/v1.ts") MockResponse().setResponseCode(403) else null }
        assertThrows(ExpiredException::class.java) { downloader().download(url("/ts/master.m3u8"), dir, 180) {} }
        val kept = dir.listFiles()!!.filter { it.extension == "ts" }.map { it.name }.toSet()
        hits.clear()
        var fails = 2
        override = { if (it == "/ts/v1.ts" && fails-- > 0) MockResponse().setResponseCode(503) else null }
        downloader().download(url("/ts/master.m3u8"), dir, 180) {}
        val refetched = hits.map { it.path!!.substringAfterLast('/') }.filter { it.endsWith(".ts") }.toSet()
        val originals = kept.map { it.take(1) + it.filter(Char::isDigit).toInt() + ".ts" }.toSet()
        assertTrue("reluat inutil: $refetched / $originals", refetched.none { it in originals })
        assertEquals(3, hits.count { it.path == "/ts/v1.ts" })
        assertTrue(dir.listFiles()!!.none { it.extension == "part" })
    }

    @Test fun refusesEncryptedAndLive() {
        override = { MockResponse().setBody("#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:2,\na.ts\n#EXT-X-ENDLIST") }
        assertThrows(EncryptedException::class.java) { downloader().download(url("/x.m3u8"), tmp.newFolder(), 0) {} }
        override = { MockResponse().setBody("#EXTM3U\n#EXTINF:2,\na.ts\n") }
        assertThrows(LiveException::class.java) { downloader().download(url("/x.m3u8"), tmp.newFolder(), 0) {} }
    }

    /** Opțional: LIVE_HLS="<url> <url>" rulează întregul lanț pe fluxuri reale. */
    @Test fun liveStream() {
        val live = System.getenv("LIVE_HLS")
        org.junit.Assume.assumeTrue(live != null)
        live!!.split(" ").forEachIndexed { i, u -> remux(HlsDownloader(emptyMap()).download(u, tmp.newFolder(), 360) {}, "live$i.mp4") }
    }
}
