package ro.cursurioffline.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.Uri
import android.os.Environment
import android.os.IBinder
import android.os.PowerManager
import android.provider.MediaStore
import android.util.Log
import android.webkit.CookieManager
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import java.io.File
import java.io.IOException
import java.security.MessageDigest
import java.util.concurrent.atomic.AtomicBoolean

/** Procesează coada pe rând: segmente → MP4 → Download/Whop/<curs>/. */
class DownloadService : Service() {
    private var worker: Thread? = null
    private val nm by lazy { getSystemService(NotificationManager::class.java) }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        nm.createNotificationChannel(NotificationChannel(CHANNEL, getString(R.string.channel), NotificationManager.IMPORTANCE_LOW))
        ServiceCompat.startForeground(this, NOTE_ID, note(null), ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
        if (worker == null) worker = Thread(::drain, "descarcari").also { it.start() }
        return START_NOT_STICKY
    }

    /** Android 15+: limita zilnică pentru dataSync a fost atinsă. */
    override fun onTimeout(startId: Int, fgsType: Int) {
        DownloadStore.all().filter { it.active }.forEach { d ->
            DownloadStore.update(d.id) { it.copy(state = State.FAILED, message = getString(R.string.err_interrupted)) }
        }
        cancelFlag.set(true)
        stopSelf()
    }

    private fun drain() {
        val lock = getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "cursuri:descarcare")
        while (true) {
            val d = DownloadStore.nextQueued() ?: break
            lock.acquire(6 * 60 * 60 * 1000L)
            try { process(d) } finally { lock.release() }
        }
        ContextCompat.getMainExecutor(this).execute {
            worker = null
            // Ceva adăugat exact la final: pornește din nou în loc să se oprească.
            if (DownloadStore.nextQueued() != null) worker = Thread(::drain, "descarcari").also { it.start() } else stopSelf()
        }
    }

    private fun process(d: Download) {
        cancelFlag.set(false)
        current = d.id
        val dir = workDir(this, d.id)
        val mp4 = File(cacheDir, dir.name + ".mp4")
        try {
            DownloadStore.update(d.id) { it.copy(state = State.RUNNING, progress = 0, message = null) }
            val playlist = HlsDownloader(d.headers, { CookieManager.getInstance().getCookie(it) }, cancelFlag)
                .download(d.url, dir, Prefs(this).maxHeight) { p ->
                    DownloadStore.update(d.id) { it.copy(progress = p) }
                    nm.notify(NOTE_ID, note(DownloadStore[d.id]))
                }
            DownloadStore.update(d.id) { it.copy(state = State.MUXING) }
            nm.notify(NOTE_ID, note(DownloadStore[d.id]))
            Remuxer(this).run(playlist, mp4, cancelFlag)
            dir.deleteRecursively()
            val uri = publish(mp4, d)
            DownloadStore.update(d.id) { it.copy(state = State.DONE, progress = 100, uri = uri.toString()) }
        } catch (e: CancelledException) {
            DownloadStore.update(d.id) { if (it.active) it.copy(state = State.CANCELLED) else it }
        } catch (e: Exception) {
            Log.e("CursuriOffline", "Descărcare eșuată", e)
            DownloadStore.update(d.id) { it.copy(state = State.FAILED, message = describe(e)) }
        } finally {
            current = null
            mp4.delete()
        }
    }

    private fun describe(e: Exception) = when (e) {
        is ExpiredException -> getString(R.string.err_expired)
        is EncryptedException -> getString(R.string.err_drm)
        is LiveException -> getString(R.string.err_live)
        is NoSpaceException -> getString(R.string.err_space, e.neededMb)
        is java.net.UnknownHostException, is java.net.SocketException, is java.net.SocketTimeoutException, is javax.net.ssl.SSLException ->
            getString(R.string.err_network)
        else -> getString(R.string.err_other, e.message ?: e.javaClass.simpleName)
    }

    private fun publish(mp4: File, d: Download): Uri {
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, d.name + ".mp4")
            put(MediaStore.MediaColumns.MIME_TYPE, "video/mp4")
            put(MediaStore.MediaColumns.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/Whop/${d.folder}")
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val uri = contentResolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: throw IOException("Nu pot crea fișierul")
        try {
            contentResolver.openOutputStream(uri)!!.use { out -> mp4.inputStream().use { it.copyTo(out, 1 shl 20) } }
            contentResolver.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
        } catch (e: Exception) {
            contentResolver.delete(uri, null, null)
            throw e
        }
        return uri
    }

    private fun note(d: Download?): Notification = NotificationCompat.Builder(this, CHANNEL)
        .setSmallIcon(R.drawable.ic_download)
        .setContentTitle(d?.name ?: getString(R.string.app_name))
        .setContentText(if (d?.state == State.MUXING) getString(R.string.st_muxing) else null)
        .setProgress(100, d?.progress ?: 0, d == null || d.state == State.MUXING)
        .setOngoing(true).setOnlyAlertOnce(true)
        .setContentIntent(PendingIntent.getActivity(this, 0, Intent(this, DownloadsActivity::class.java), PendingIntent.FLAG_IMMUTABLE))
        .build()

    companion object {
        private const val CHANNEL = "descarcari"
        private const val NOTE_ID = 1
        private val cancelFlag = AtomicBoolean(false)
        @Volatile private var current: String? = null

        fun workDir(c: Context, id: String): File {
            val hash = MessageDigest.getInstance("SHA-256").digest(id.toByteArray()).take(12).joinToString("") { "%02x".format(it) }
            return File(c.filesDir, "work/$hash")
        }

        fun enqueue(c: Context, d: Download) {
            DownloadStore.put(d.copy(state = State.QUEUED, message = null))
            ContextCompat.startForegroundService(c, Intent(c, DownloadService::class.java))
        }

        fun cancel(id: String) {
            if (current == id) cancelFlag.set(true)
            else DownloadStore.update(id) { if (it.state == State.QUEUED) it.copy(state = State.CANCELLED) else it }
        }
    }
}
