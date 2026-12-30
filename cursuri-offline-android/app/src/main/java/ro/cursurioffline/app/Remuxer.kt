package ro.cursurioffline.app

import android.content.Context
import android.net.Uri
import android.os.Handler
import android.os.Looper
import androidx.annotation.OptIn
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.UnstableApi
import androidx.media3.transformer.Composition
import androidx.media3.transformer.ExportException
import androidx.media3.transformer.ExportResult
import androidx.media3.transformer.InAppMp4Muxer
import androidx.media3.transformer.Transformer
import java.io.File
import java.io.IOException
import java.util.concurrent.atomic.AtomicBoolean

/** Rescrie playlistul local ca MP4. Doar reîmpachetează; nu recodează, deci calitatea rămâne identică. */
@OptIn(UnstableApi::class)
class Remuxer(private val context: Context) {
    fun start(playlist: File, output: File, looper: Looper, onEnd: (Exception?) -> Unit): Transformer {
        val transformer = Transformer.Builder(context)
            .setMaxDelayBetweenMuxerSamplesMs(180_000) // implicit 25 s: prea puțin pe telefoane lente sau ocupate
            .setLooper(looper)
            .setMuxerFactory(FrameBoundaryMuxer.Factory(InAppMp4Muxer.Factory()))
            .addListener(object : Transformer.Listener {
                override fun onCompleted(composition: Composition, result: ExportResult) = onEnd(null)
                override fun onError(composition: Composition, result: ExportResult, e: ExportException) = onEnd(e)
            })
            .build()
        val item = MediaItem.Builder().setUri(Uri.fromFile(playlist)).setMimeType(MimeTypes.APPLICATION_M3U8).build()
        transformer.start(item, output.path)
        return transformer
    }

    /** Varianta blocantă, pentru firul de lucru al serviciului. */
    fun run(playlist: File, output: File, cancelled: AtomicBoolean) {
        val main = Handler(Looper.getMainLooper())
        val lock = Object()
        var ended = false
        var error: Exception? = null
        var transformer: Transformer? = null
        main.post {
            try {
                transformer = start(playlist, output, Looper.getMainLooper()) { e -> synchronized(lock) { error = e; ended = true; lock.notifyAll() } }
            } catch (e: RuntimeException) {
                synchronized(lock) { error = e; ended = true; lock.notifyAll() }
            }
        }
        synchronized(lock) {
            while (!ended) {
                if (cancelled.get()) {
                    main.post { transformer?.cancel() }
                    throw CancelledException()
                }
                lock.wait(500)
            }
        }
        error?.let { throw IOException("Conversia MP4 a eșuat: ${it.message}", it) }
    }
}
