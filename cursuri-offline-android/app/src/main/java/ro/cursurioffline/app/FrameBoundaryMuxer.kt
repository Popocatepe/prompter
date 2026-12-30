package ro.cursurioffline.app

import androidx.annotation.OptIn
import androidx.media3.common.Format
import androidx.media3.common.Metadata
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.UnstableApi
import androidx.media3.muxer.BufferInfo
import androidx.media3.muxer.Muxer
import com.google.common.collect.ImmutableList
import java.nio.ByteBuffer

/**
 * Ocolește un defect din H264Reader/H265Reader (Media3 ≤ 1.11.2): când un start code e tăiat între două pachete TS,
 * ultimul octet al unui cadru ajunge la începutul cadrului următor și muxer-ul aruncă „Invalid Nal units”.
 * Fluxul de octeți e corect, doar granița e greșită, deci octeții dinaintea primului start code revin la cadrul anterior.
 */
@OptIn(UnstableApi::class)
class FrameBoundaryMuxer(private val inner: Muxer) : Muxer {
    private class Sample(val data: ByteArray, val info: BufferInfo)

    private val video = HashSet<Int>()
    private val pending = HashMap<Int, Sample>()

    override fun addTrack(format: Format): Int = inner.addTrack(format).also {
        if (format.sampleMimeType == MimeTypes.VIDEO_H264 || format.sampleMimeType == MimeTypes.VIDEO_H265) video += it
    }

    override fun writeSampleData(trackId: Int, byteBuffer: ByteBuffer, bufferInfo: BufferInfo) {
        if (trackId !in video) return inner.writeSampleData(trackId, byteBuffer, bufferInfo)
        val data = ByteArray(byteBuffer.remaining()).also { byteBuffer.get(it) }
        val stray = strayBytes(data)
        pending.remove(trackId)?.let { write(trackId, if (stray > 0) it.data + data.copyOf(stray) else it.data, it.info) }
        pending[trackId] = Sample(if (stray > 0) data.copyOfRange(stray, data.size) else data, bufferInfo)
    }

    private fun write(track: Int, data: ByteArray, info: BufferInfo) =
        inner.writeSampleData(track, ByteBuffer.wrap(data), BufferInfo(info.presentationTimeUs, data.size, info.flags))

    override fun addMetadataEntry(metadataEntry: Metadata.Entry) = inner.addMetadataEntry(metadataEntry)

    override fun close() {
        try { pending.forEach { (t, s) -> write(t, s.data, s.info) } } finally { pending.clear(); inner.close() }
    }

    class Factory(private val inner: Muxer.Factory) : Muxer.Factory {
        override fun create(path: String): Muxer = FrameBoundaryMuxer(inner.create(path))
        override fun getSupportedSampleMimeTypes(trackType: Int): ImmutableList<String> = inner.getSupportedSampleMimeTypes(trackType)
    }

    companion object {
        /** Câți octeți preced primul start code (0 dacă începe corect sau dacă nu există niciunul în apropiere). */
        fun strayBytes(d: ByteArray): Int {
            for (i in 0..minOf(3, d.size - 3)) {
                if (d[i].toInt() == 0 && d[i + 1].toInt() == 0 && (d[i + 2].toInt() == 1 || (i + 3 < d.size && d[i + 2].toInt() == 0 && d[i + 3].toInt() == 1))) return i
            }
            return 0
        }
    }
}
