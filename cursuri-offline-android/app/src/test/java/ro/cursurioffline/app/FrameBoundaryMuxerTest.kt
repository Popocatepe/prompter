package ro.cursurioffline.app

import androidx.media3.common.Format
import androidx.media3.common.Metadata
import androidx.media3.muxer.BufferInfo
import androidx.media3.muxer.Muxer
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.nio.ByteBuffer

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = android.app.Application::class)
class FrameBoundaryMuxerTest {
    @Test fun strayByteReturnsToPreviousFrame() {
        val out = mutableListOf<Pair<Long, List<Int>>>()
        val m = FrameBoundaryMuxer(object : Muxer {
            override fun addTrack(format: Format) = 0
            override fun writeSampleData(trackId: Int, byteBuffer: ByteBuffer, bufferInfo: BufferInfo) {
                assertEquals(byteBuffer.remaining(), bufferInfo.size)
                out += bufferInfo.presentationTimeUs to List(byteBuffer.remaining()) { byteBuffer.get().toInt() }
            }
            override fun addMetadataEntry(metadataEntry: Metadata.Entry) = Unit
            override fun close() = Unit
        })
        m.addTrack(Format.Builder().setSampleMimeType("video/avc").build())
        fun put(t: Long, vararg b: Byte) = m.writeSampleData(0, ByteBuffer.wrap(b), BufferInfo(t, b.size, 0))
        put(1, 0, 0, 0, 1, 9, 5)
        put(2, 7, 0, 0, 1, 9, 6)
        put(3, 0, 0, 1, 9, 8)
        m.close()
        assertEquals(listOf(1L to listOf(0, 0, 0, 1, 9, 5, 7), 2L to listOf(0, 0, 1, 9, 6), 3L to listOf(0, 0, 1, 9, 8)), out)
    }
}
