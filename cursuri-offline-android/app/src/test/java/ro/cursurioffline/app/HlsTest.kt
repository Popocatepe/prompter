package ro.cursurioffline.app

import org.junit.Assert.*
import org.junit.Test

class HlsTest {
    private val master = Hls.parse(javaClass.getResource("/ts/master.m3u8")!!.readText(), "https://x.test/d/master.m3u8") as Hls.Master

    @Test fun masterKeepsQuotedCommasAndResolvesUris() {
        assertEquals(listOf(1080, 180), master.variants.map { it.height })
        assertEquals("mp4a.40.2,avc1.640015", master.variants[0].codecs)
        assertEquals("https://x.test/d/audio.m3u8?token=x", master.audio.single().uri)
        assertFalse(master.encrypted)
    }

    @Test fun picksBestWithinLimitElseSmallest() {
        assertEquals(1080, Hls.pick(master, 0).height)
        assertEquals(180, Hls.pick(master, 720).height)
        assertEquals(180, Hls.pick(master, 100).height)
    }

    @Test fun byteRangesContinueFromPrevious() {
        val m = Hls.parse("#EXTM3U\n#EXT-X-MAP:URI=\"f.mp4\",BYTERANGE=\"10@0\"\n#EXTINF:2,\n#EXT-X-BYTERANGE:100@10\nf.mp4\n#EXTINF:2,\n#EXT-X-BYTERANGE:50\nf.mp4\n", "https://x.test/p.m3u8") as Hls.Media
        assertEquals(listOf(Hls.Range(10, 100), Hls.Range(110, 50)), m.segments.map { it.part.range })
        assertEquals(Hls.Range(0, 10), m.segments[0].init!!.range)
        assertFalse(m.ended)
    }

    @Test fun flagsEncryption() {
        fun enc(tag: String) = Hls.parse("#EXTM3U\n$tag\n#EXTINF:2,\na.ts\n#EXT-X-ENDLIST", "https://x.test/p.m3u8").encrypted
        assertTrue(enc("#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\",KEYFORMAT=\"com.apple.streamingkeydelivery\""))
        assertTrue(enc("#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:x\""))
        assertFalse(enc("#EXT-X-KEY:METHOD=NONE"))
    }

    @Test fun rejectsNonPlaylist() { assertThrows(IllegalArgumentException::class.java) { Hls.parse("<html>", "https://x.test/") } }

    @Test fun detectorKeepsMastersOnly() {
        fun id(u: String) = StreamDetector.detect(u, emptyMap())?.id
        assertEquals("mux:AbC", id("https://stream.mux.com/AbC.m3u8?token=1"))
        assertEquals(id("https://stream.mux.com/AbC.m3u8?token=1"), id("https://stream.mux.com/AbC.m3u8?token=2"))
        assertNull(id("https://manifest-x.edgemv.mux.com/z/rendition.m3u8?s=1"))
        assertNull(id("https://image.mux.com/AbC/thumbnail.jpg"))
        assertNull(id("http://stream.mux.com/AbC.m3u8"))
        val s = StreamDetector.detect("https://stream.mux.com/A.m3u8", mapOf("referer" to "r", "Authorization" to "secret"))!!
        assertEquals(mapOf("referer" to "r"), s.headers)
    }

    @Test fun safeNames() {
        assertEquals("a b c", safeName(" a/b:c?. ", "x"))
        assertEquals("x", safeName("../..", "x").ifEmpty { "x" }.let { if (it.contains("..")) "bad" else "x" })
        assertEquals("Lecția 1", safeName("Lecția\n1", "x"))
        assertEquals("x", safeName("///", "x"))
    }
}
