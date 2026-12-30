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
import android.os.Environment
import android.os.IBinder
import android.os.PowerManager
import android.provider.MediaStore
import android.util.Log
import android.webkit.CookieManager
import android.webkit.MimeTypeMap
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import java.io.File
import java.io.IOException
import java.security.MessageDigest
import java.time.format.DateTimeFormatter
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
        try {
            DownloadStore.update(d.id) { it.copy(state = State.RUNNING, progress = 0, message = null, outputs = emptyList()) }
            nm.notify(NOTE_ID, note(d))
            val missing = if (d.lesson != null) lesson(d, LessonSource.parse(d.lesson)) else { saved(d, video(d, d.url, d.headers)); emptyList() }
            DownloadStore.update(d.id) {
                if (missing.isEmpty()) it.copy(state = State.DONE, progress = 100)
                else it.copy(state = State.FAILED, message = getString(R.string.err_missing, missing.joinToString(", ")))
            }
        } catch (e: CancelledException) {
            DownloadStore.update(d.id) { if (it.active) it.copy(state = State.CANCELLED) else it }
        } catch (e: AuthException) {
            // Fără autorizare ar eșua la rând tot cursul.
            DownloadStore.all().filter { it.id == d.id || (it.state == State.QUEUED && it.lesson != null) }.forEach { q ->
                DownloadStore.update(q.id) { it.copy(state = State.FAILED, message = getString(R.string.err_auth)) }
            }
        } catch (e: Exception) {
            Log.e("CursuriOffline", "Descărcare eșuată", e)
            DownloadStore.update(d.id) { it.copy(state = State.FAILED, message = describe(e)) }
        } finally {
            current = null
        }
    }

    private fun saved(d: Download, o: Output) = DownloadStore.update(d.id) { it.copy(outputs = it.outputs + o, uri = o.uri) }

    private fun cookies(url: String): String? = CookieManager.getInstance().getCookie(url)

    private fun lesson(d: Download, source: LessonSource): List<String> {
        val tmp = File(cacheDir, "lectie").apply { mkdirs() }
        val load = {
            when (source) {
                is LessonSource.Page -> source.lesson
                is LessonSource.Api -> WhopApi.of(this).lesson(source.id).also { it.checkUnlocked(source.startedAt) }
            }
        }
        val http = Http(d.headers, ::cookies, cancelFlag)
        return LessonSaver(http, tmp, { file, name -> publish(file, name, d.folder) }, { url -> video(d, url, d.headers) }).run(d.name, load) { saved(d, it) }
    }

    private fun video(d: Download, url: String, headers: Map<String, String>): Output {
        val dir = workDir(this, d.id)
        val mp4 = File(cacheDir, dir.name + ".mp4")
        try {
            val playlist = HlsDownloader(headers, ::cookies, cancelFlag).download(url, dir, Prefs(this).maxHeight) { p ->
                DownloadStore.update(d.id) { it.copy(progress = p) }
                nm.notify(NOTE_ID, note(DownloadStore[d.id]))
            }
            DownloadStore.update(d.id) { it.copy(state = State.MUXING) }
            nm.notify(NOTE_ID, note(DownloadStore[d.id]))
            Remuxer(this).run(playlist, mp4, cancelFlag)
            dir.deleteRecursively()
            return publish(mp4, d.name + ".mp4", d.folder)
        } finally {
            mp4.delete()
        }
    }

    private fun describe(e: Exception) = when (e) {
        is ExpiredException -> getString(R.string.err_expired)
        is EncryptedException -> getString(R.string.err_drm)
        is LiveException -> getString(R.string.err_live)
        is NoSpaceException -> getString(R.string.err_space, e.neededMb)
        is AccessException -> getString(R.string.err_access)
        is LockedException -> e.on?.let { getString(R.string.err_locked, it.format(DateTimeFormatter.ofPattern("dd.MM.yyyy"))) } ?: getString(R.string.err_not_started)
        is java.net.UnknownHostException, is java.net.SocketException, is java.net.SocketTimeoutException, is javax.net.ssl.SSLException ->
            getString(R.string.err_network)
        // Serverul a închis conexiunea la mijloc.
        else -> if (e.cause is java.io.EOFException) getString(R.string.err_network) else getString(R.string.err_other, e.message ?: e.javaClass.simpleName)
    }

    private fun publish(file: File, name: String, folder: String): Output {
        val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase()) ?: "application/octet-stream"
        val path = "${Environment.DIRECTORY_DOWNLOADS}/Whop/$folder/"
        // La reluare înlocuiește versiunea salvată de aplicație, în loc să adauge „(1)”.
        contentResolver.delete(
            MediaStore.Downloads.EXTERNAL_CONTENT_URI,
            "${MediaStore.MediaColumns.RELATIVE_PATH}=? AND ${MediaStore.MediaColumns.DISPLAY_NAME}=?", arrayOf(path, name),
        )
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, name)
            put(MediaStore.MediaColumns.MIME_TYPE, mime)
            put(MediaStore.MediaColumns.RELATIVE_PATH, path)
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val uri = contentResolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: throw IOException("Nu pot crea fișierul")
        try {
            contentResolver.openOutputStream(uri)!!.use { out -> file.inputStream().use { it.copyTo(out, 1 shl 20) } }
            contentResolver.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
        } catch (e: Exception) {
            contentResolver.delete(uri, null, null)
            throw e
        }
        return Output(name, uri.toString())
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

        fun enqueue(c: Context, d: Download) = enqueue(c, listOf(d))

        fun enqueue(c: Context, list: List<Download>) {
            if (list.isEmpty()) return
            DownloadStore.putAll(list.map { it.copy(state = State.QUEUED, message = null) })
            ContextCompat.startForegroundService(c, Intent(c, DownloadService::class.java))
        }

        fun cancel(id: String) {
            if (current == id) cancelFlag.set(true)
            else DownloadStore.update(id) { if (it.state == State.QUEUED) it.copy(state = State.CANCELLED) else it }
        }

        /** Întâi coada, apoi cea în lucru, ca nimic să nu mai pornească între timp. */
        fun cancelAll() {
            DownloadStore.all().filter { it.state == State.QUEUED }.forEach { d ->
                DownloadStore.update(d.id) { if (it.state == State.QUEUED) it.copy(state = State.CANCELLED) else it }
            }
            current?.let(::cancel)
        }
    }
}
