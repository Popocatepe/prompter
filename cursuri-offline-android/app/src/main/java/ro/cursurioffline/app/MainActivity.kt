package ro.cursurioffline.app

import android.Manifest
import android.annotation.SuppressLint
import android.app.DownloadManager
import android.content.ClipData
import android.content.ClipboardManager
import android.content.DialogInterface
import android.content.Intent
import android.graphics.Bitmap
import android.net.ConnectivityManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.SystemClock
import android.text.format.Formatter
import android.view.View
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.ServiceWorkerClient
import android.webkit.ServiceWorkerController
import android.webkit.URLUtil
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Toast
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.updatePadding
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import org.json.JSONTokener
import ro.cursurioffline.app.databinding.ActivityMainBinding
import ro.cursurioffline.app.databinding.DialogConnectBinding
import ro.cursurioffline.app.databinding.DialogSaveBinding
import java.util.concurrent.Executors

fun padForSystemBars(v: View) = ViewCompat.setOnApplyWindowInsetsListener(v) { view, insets ->
    val i = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime())
    view.updatePadding(i.left, i.top, i.right, i.bottom)
    WindowInsetsCompat.CONSUMED
}

class MainActivity : AppCompatActivity() {
    private enum class Kind { VIDEO, DRM, LIVE }
    private class Found(var stream: Stream, val kind: Kind)

    private lateinit var ui: ActivityMainBinding
    private lateinit var web: WebView
    private val prefs by lazy { Prefs(this) }
    private val probe = Executors.newSingleThreadExecutor()
    private val io = Executors.newSingleThreadExecutor()
    private val askNotifications = registerForActivityResult(ActivityResultContracts.RequestPermission()) {}

    /** Doar pe firul principal: ce s-a găsit pe pagina curentă. */
    private val found = LinkedHashMap<String, Found>()
    private var pagePath: String? = null
    private var pageVersion = 0
    private var lastCrash = -30_001L
    private var pkce: Pkce? = null
    /** Adresa cursului de la care utilizatorul a pornit conectarea. */
    private var returnTo: String? = null

    /** Doar pe firul [probe]: sub-playlisturi ale unor fluxuri deja listate. */
    private val children = HashSet<String>()
    private val refresh = { showStatus() }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        ui = ActivityMainBinding.inflate(layoutInflater)
        setContentView(ui.root)
        padForSystemBars(ui.root)
        setupWeb()
        setupMenu()
        ui.download.setOnClickListener { chooseAndSave() }
        ui.wholeCourse.setOnClickListener { wholeCourse() }
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() { if (web.canGoBack()) web.goBack() else moveTaskToBack(true) }
        })
        if (Build.VERSION.SDK_INT >= 33) askNotifications.launch(Manifest.permission.POST_NOTIFICATIONS)
        if (savedInstanceState == null || web.restoreState(savedInstanceState) == null) web.loadUrl(HOME)
    }

    override fun onSaveInstanceState(outState: Bundle) { super.onSaveInstanceState(outState); web.saveState(outState) }
    override fun onStart() { super.onStart(); DownloadStore.listen(refresh) }
    override fun onStop() { DownloadStore.unlisten(refresh); CookieManager.getInstance().flush(); super.onStop() }
    override fun onDestroy() { probe.shutdownNow(); io.shutdownNow(); web.destroy(); super.onDestroy() }

    @SuppressLint("SetJavaScriptEnabled")
    private fun setupWeb() {
        web = WebView(this)
        ui.webHolder.addView(web, ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
        web.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
        }
        CookieManager.getInstance().setAcceptThirdPartyCookies(web, true)
        web.webViewClient = Client()
        web.webChromeClient = object : WebChromeClient() {
            override fun onProgressChanged(view: WebView, p: Int) {
                ui.pageProgress.progress = p
                ui.pageProgress.visibility = if (p in 1..99) View.VISIBLE else View.INVISIBLE
            }
        }
        web.setDownloadListener { url, ua, disposition, mime, _ -> saveFile(url, ua, disposition, mime) }
        ServiceWorkerController.getInstance().setServiceWorkerClient(object : ServiceWorkerClient() {
            override fun shouldInterceptRequest(request: WebResourceRequest): WebResourceResponse? {
                inspect(request.url.toString(), request.requestHeaders)
                return null
            }
        })
        // Plasă de siguranță: unele playere cer playlistul pe căi pe care WebView nu le raportează.
        if (WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT) && WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)) {
            WebViewCompat.addWebMessageListener(web, "cursuriOffline", ORIGINS) { _, message, origin, _, _ ->
                message.data?.let { inspect(it, mapOf("Referer" to "$origin/")) }
            }
            WebViewCompat.addDocumentStartJavaScript(web, WATCHER, ORIGINS)
        }
    }

    private inner class Client : WebViewClient() {
        override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
            inspect(request.url.toString(), request.requestHeaders)
            return null
        }

        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) = finishConnect(request.url) || request.url.scheme != "https"

        /** Android a oprit motorul paginii (de obicei memorie puțină). Refacem doar pagina; descărcările continuă. */
        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            if (view !== web) return true
            val url = view.url ?: HOME
            ui.webHolder.removeView(view)
            view.destroy()
            pagePath = null
            setupWeb()
            // Două căderi apropiate: pagina însăși e problema, nu o reîncărca la nesfârșit.
            val now = SystemClock.elapsedRealtime()
            if (now - lastCrash > 30_000) web.loadUrl(url) else ui.status.setText(R.string.page_crashed)
            lastCrash = now
            return true
        }

        override fun onPageStarted(view: WebView, url: String, favicon: Bitmap?) {
            if (finishConnect(Uri.parse(url))) view.stopLoading() else pageChanged(url)
        }
        override fun doUpdateVisitedHistory(view: WebView, url: String, isReload: Boolean) = pageChanged(url)
    }

    private fun pageChanged(url: String) {
        val uri = Uri.parse(url)
        // Domeniul e mereu vizibil, ca utilizatorul să știe unde își introduce datele.
        ui.toolbar.subtitle = uri.host
        val path = uri.host + uri.path
        if (path == pagePath) return
        pagePath = path
        pageVersion++
        found.clear()
        ui.wholeCourse.visibility = if (CourseRef.parse(url) != null && !onLesson()) View.VISIBLE else View.GONE
        showStatus()
        // Lecție fără video (text, PDF): nu apare niciun flux care să pornească salvarea automată.
        val version = pageVersion
        if (prefs.auto && onLesson()) web.postDelayed({ if (version == pageVersion && prefs.auto && videos().isEmpty()) savePage(null) }, 6000)
    }

    private fun onLesson() = pagePath?.let { Regex("/lessons?/|lesn_").containsMatchIn(it) } == true

    /** Chemat de pe orice fir. */
    private fun inspect(url: String, headers: Map<String, String>) {
        val s = StreamDetector.detect(url, headers) ?: return
        val full = s.copy(headers = mapOf("User-Agent" to userAgent, "Referer" to HOME) + s.headers.mapKeys { (k, _) -> canonical(k) })
        runOnUiThread {
            val version = pageVersion
            found[s.id]?.let { it.stream = full; refreshSaved(full); return@runOnUiThread }
            if (!probe.isShutdown) probe.execute { classify(full, version) }
        }
    }

    private fun classify(s: Stream, version: Int) {
        if (s.id in children) return
        val kind = try {
            val p = HlsDownloader(s.headers, { CookieManager.getInstance().getCookie(it) }).playlist(s.url)
            if (p is Hls.Master) {
                (p.variants.map { it.uri } + p.audio.mapNotNull { it.uri }).forEach { u -> StreamDetector.detect(u, emptyMap())?.let { children += it.id } }
            }
            if (p is Hls.Media && !p.ended) Kind.LIVE else Kind.VIDEO
        } catch (e: EncryptedException) {
            Kind.DRM
        } catch (e: Exception) {
            return
        }
        runOnUiThread {
            if (version != pageVersion || isDestroyed) return@runOnUiThread
            val isNew = found.put(s.id, Found(s, kind)) == null
            refreshSaved(s)
            showStatus()
            // Titlul lecției apare în pagină puțin după video.
            if (isNew && kind == Kind.VIDEO && prefs.auto && DownloadStore[s.id] == null) {
                web.postDelayed({ if (version == pageVersion && prefs.auto) autoSave(s) }, 1500)
            }
        }
    }

    /** Lecția redeschisă aduce un link nou: îl folosim la reluare. */
    private fun refreshSaved(s: Stream) = DownloadStore.update(s.id) { if (it.active || it.state == State.DONE) it else it.copy(url = s.url, headers = s.headers) }

    private val userAgent: String by lazy { android.webkit.WebSettings.getDefaultUserAgent(this) }
    private fun canonical(k: String) = when (k.lowercase()) { "user-agent" -> "User-Agent"; "referer" -> "Referer"; else -> "Origin" }

    private fun videos() = found.values.filter { it.kind == Kind.VIDEO }.map { it.stream }

    private fun showStatus() {
        val v = videos()
        ui.download.isEnabled = v.isNotEmpty() || onLesson()
        ui.download.visibility = if (ui.download.isEnabled || ui.wholeCourse.visibility != View.VISIBLE) View.VISIBLE else View.GONE
        val known = v.singleOrNull()?.let { DownloadStore[it.id] }
        ui.status.text = when {
            known != null -> getString(R.string.found_done, known.name)
            v.size > 1 -> getString(R.string.found_many, v.size)
            v.size == 1 -> getString(R.string.found, web.title.orEmpty().ifBlank { getString(R.string.default_lesson) })
            found.values.any { it.kind == Kind.DRM } -> getString(R.string.found_drm)
            found.values.any { it.kind == Kind.LIVE } -> getString(R.string.found_live)
            else -> getString(if (onLesson()) R.string.hint_lesson else R.string.hint)
        }
    }

    private fun chooseAndSave() {
        val v = videos()
        if (v.size < 2) return askName(v.firstOrNull())
        val labels = v.mapIndexed { i, s -> DownloadStore[s.id]?.name ?: "Video ${i + 1}" }.toTypedArray()
        MaterialAlertDialogBuilder(this).setTitle(R.string.pick_video).setItems(labels) { _, i -> askName(v[i]) }.show()
    }

    /** [s] null: lecție fără video, se salvează doar pagina. */
    private fun askName(s: Stream?) = lessonTitle { title ->
        val d = DialogSaveBinding.inflate(layoutInflater)
        val folder = prefs.folder ?: getString(R.string.default_folder)
        d.name.setText(s?.let { DownloadStore[it.id]?.name } ?: savedPage()?.name ?: numbered(folder, title))
        d.folder.setText(folder)
        MaterialAlertDialogBuilder(this).setTitle(R.string.download).setView(d.root)
            .setPositiveButton(R.string.download) { _, _ -> save(s, d.name.text.toString(), d.folder.text.toString()) }
            .setNegativeButton(R.string.cancel, null).show()
    }

    private fun autoSave(s: Stream) = lessonTitle { title ->
        val folder = prefs.folder ?: getString(R.string.default_folder)
        if (DownloadStore[s.id] == null) save(s, savedPage()?.name ?: numbered(folder, title), folder)
    }

    private fun save(s: Stream?, name: String, folder: String) {
        val f = safeName(folder, getString(R.string.default_folder))
        val n = safeName(name, getString(R.string.default_lesson))
        prefs.folder = f
        if (s != null && DownloadStore[s.id]?.active != true) DownloadService.enqueue(this, Download(s.id, s.url, s.headers, n, f))
        savePage(n)
        Toast.makeText(this, R.string.queued_toast, Toast.LENGTH_SHORT).show()
    }

    private fun savedPage() = DownloadStore["page:$pagePath"]

    /** Textul, linkurile și fișierele vizibile în lecția deschisă. */
    private fun savePage(name: String?) {
        val id = "page:$pagePath"
        val old = DownloadStore[id]
        if (old != null && (old.active || name == null)) return
        web.evaluateJavascript(PageReader.SCRIPT) { json ->
            val source = runCatching { LessonSource.parse(JSONTokener(json).nextValue() as String) as LessonSource.Page }.getOrNull()
            if (source == null || isDestroyed || LessonPage.isEmpty(source.lesson)) return@evaluateJavascript
            val folder = prefs.folder ?: getString(R.string.default_folder)
            val n = name ?: numbered(folder, safeName(source.lesson.title, getString(R.string.default_lesson)))
            DownloadService.enqueue(this, Download(id, "", headers(), n, folder, lesson = source.toJson()))
        }
    }

    private fun headers() = mapOf("User-Agent" to userAgent, "Referer" to HOME)

    private fun numbered(folder: String, title: String): String {
        val last = DownloadStore.all().filter { it.folder == folder }.mapNotNull { it.name.substringBefore(" - ").toIntOrNull() }.maxOrNull() ?: 0
        return "%02d - %s".format(last + 1, title)
    }

    private fun wholeCourse() {
        val url = web.url
        if (prefs.clientId == null) { returnTo = url; return showConnect() }
        if (prefs.tokens == null) { returnTo = url; return startConnect() }
        val ref = CourseRef.parse(url) ?: return toast(R.string.open_course_first)
        toast(R.string.reading_course)
        background({
            val api = WhopApi.of(this)
            if (ref.courseId != null) listOf(ref.courseId to "") else api.courses(ref.experienceId!!)
        }) { list ->
            when (list.size) {
                0 -> toast(R.string.no_courses)
                1 -> readCourse(list[0].first)
                else -> MaterialAlertDialogBuilder(this).setTitle(R.string.pick_course)
                    .setItems(list.map { it.second }.toTypedArray()) { _, i -> readCourse(list[i].first) }.show()
            }
        }
    }

    private fun readCourse(id: String) = background({ WhopApi.of(this).course(id) }) { c ->
        val jobs = CoursePlan.build(c, headers())
        val fresh = jobs.filter { DownloadStore[it.id]?.let { d -> d.active || d.state == State.DONE } != true }
        if (fresh.isEmpty()) return@background toast(R.string.course_done)
        val free = Formatter.formatShortFileSize(this, filesDir.usableSpace)
        val text = StringBuilder(getString(R.string.course_summary, jobs.size, c.chapters.count { it.lessons.isNotEmpty() }, duration(c.durationSeconds), free, CoursePlan.folder(c)))
        if (fresh.size < jobs.size) text.append(getString(R.string.course_saved_already, jobs.size - fresh.size))
        if (c.lockedByOrder > 0) text.append(getString(R.string.course_locked, c.lockedByOrder))
        if (getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered) text.append(getString(R.string.course_metered))
        text.append(getString(R.string.course_rights))
        MaterialAlertDialogBuilder(this).setTitle(c.title).setMessage(text)
            .setPositiveButton(R.string.whole_course) { _, _ ->
                DownloadService.enqueue(this, fresh)
                Toast.makeText(this, getString(R.string.course_queued, fresh.size), Toast.LENGTH_SHORT).show()
                startActivity(Intent(this, DownloadsActivity::class.java))
            }
            .setNegativeButton(R.string.cancel, null).show()
    }

    private fun duration(s: Long) = if (s < 3600) "${(s + 59) / 60} min" else "${s / 3600} h ${s % 3600 / 60} min"

    private fun toast(text: Int) = Toast.makeText(this, text, Toast.LENGTH_LONG).show()

    private fun <T> background(work: () -> T, done: (T) -> Unit) = io.execute {
        val r = runCatching(work)
        runOnUiThread {
            if (isDestroyed) return@runOnUiThread
            r.onSuccess(done).onFailure { e ->
                when (e) {
                    is AuthException -> { returnTo = web.url; startConnect() }
                    is AccessException -> MaterialAlertDialogBuilder(this).setMessage(R.string.course_denied).setPositiveButton(android.R.string.ok, null).show()
                    else -> Toast.makeText(this, getString(R.string.err_other, e.message ?: e.javaClass.simpleName), Toast.LENGTH_LONG).show()
                }
            }
        }
    }

    private fun showConnect() {
        val d = DialogConnectBinding.inflate(layoutInflater)
        d.redirect.text = WhopApi.REDIRECT
        d.appId.setText(prefs.clientId)
        d.copy.setOnClickListener {
            getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("", WhopApi.REDIRECT))
            toast(R.string.copied)
        }
        val dialog = MaterialAlertDialogBuilder(this).setTitle(R.string.connect_title).setView(d.root)
            .setPositiveButton(R.string.connect, null)
            .setNeutralButton(R.string.open_page) { _, _ -> web.loadUrl(DASHBOARD) }
            .setNegativeButton(R.string.cancel, null).show()
        dialog.getButton(DialogInterface.BUTTON_POSITIVE).setOnClickListener {
            val id = d.appId.text.toString().trim()
            if (!id.matches(Regex("app_[A-Za-z0-9]+"))) { d.idLayout.error = getString(R.string.bad_app_id); return@setOnClickListener }
            if (id != prefs.clientId) prefs.tokens = null
            prefs.clientId = id
            dialog.dismiss()
            startConnect()
        }
    }

    private fun startConnect() {
        val p = Pkce().also { pkce = it }
        toast(R.string.connecting)
        web.loadUrl(p.authorizeUrl(prefs.clientId!!))
    }

    /** Whop revine la adresa locală cu un cod de unică folosință. Întoarce true dacă adresa era aceea. */
    private fun finishConnect(url: Uri): Boolean {
        if (!url.toString().startsWith(WhopApi.REDIRECT)) return false
        val p = pkce ?: return true
        pkce = null
        val code = url.getQueryParameter("code")
        web.loadUrl(returnTo?.takeIf { CourseRef.parse(it) != null } ?: HOME)
        if (code == null || url.getQueryParameter("state") != p.state) {
            connectFailed(url.getQueryParameter("error_description") ?: url.getQueryParameter("error") ?: "state")
            return true
        }
        io.execute {
            val r = runCatching { WhopApi.of(this).exchange(code, p.verifier) }
            runOnUiThread { if (!isDestroyed) r.onSuccess { toast(R.string.connected) }.onFailure { connectFailed(it.message.orEmpty()) } }
        }
        return true
    }

    private fun connectFailed(why: String) {
        MaterialAlertDialogBuilder(this).setMessage(getString(R.string.connect_failed, why))
            .setPositiveButton(R.string.connection) { _, _ -> showConnect() }
            .setNegativeButton(R.string.cancel, null).show()
    }

    private fun lessonTitle(use: (String) -> Unit) {
        var answered = false
        fun answer(raw: String) {
            if (answered || isDestroyed) return
            answered = true
            use(safeName(raw.substringBefore(" | Whop"), getString(R.string.default_lesson)))
        }
        web.evaluateJavascript("(document.querySelector('h1')?.innerText || document.title || '')") { json ->
            answer(runCatching { JSONTokener(json).nextValue() as? String }.getOrNull().orEmpty())
        }
        web.postDelayed({ answer("") }, 1500) // pagină blocată: continuă cu numele implicit
    }

    /** Atașamente (PDF, arhive) pe care pagina le oferă la descărcare. */
    private fun saveFile(url: String, ua: String, disposition: String?, mime: String?) {
        if (!url.startsWith("https://")) return Toast.makeText(this, R.string.file_unsupported, Toast.LENGTH_LONG).show()
        val name = safeName(URLUtil.guessFileName(url, disposition, mime), "fisier")
        val folder = prefs.folder ?: getString(R.string.default_folder)
        val r = DownloadManager.Request(Uri.parse(url)).setMimeType(mime).addRequestHeader("User-Agent", ua)
            .setNotificationVisibility(DownloadManager.Request.VISIBILITY_VISIBLE_NOTIFY_COMPLETED)
            .setDestinationInExternalPublicDir(Environment.DIRECTORY_DOWNLOADS, "Whop/$folder/$name")
        CookieManager.getInstance().getCookie(url)?.let { r.addRequestHeader("Cookie", it) }
        getSystemService(DownloadManager::class.java).enqueue(r)
        Toast.makeText(this, getString(R.string.file_queued, name), Toast.LENGTH_SHORT).show()
    }

    private fun setupMenu() {
        ui.toolbar.menu.findItem(R.id.auto).isChecked = prefs.auto
        ui.toolbar.setOnMenuItemClickListener { item ->
            when (item.itemId) {
                R.id.downloads -> startActivity(Intent(this, DownloadsActivity::class.java))
                R.id.course -> wholeCourse()
                R.id.connection -> showConnect()
                R.id.reload -> web.reload()
                R.id.home -> web.loadUrl(HOME)
                R.id.auto -> { prefs.auto = !prefs.auto; item.isChecked = prefs.auto }
                R.id.quality -> pickQuality()
                R.id.logout -> logout()
            }
            true
        }
    }

    private fun pickQuality() {
        val heights = intArrayOf(0, 1080, 720, 480)
        val labels = heights.map { if (it == 0) getString(R.string.quality_best) else "${it}p" }.toTypedArray()
        MaterialAlertDialogBuilder(this).setTitle(R.string.quality)
            .setSingleChoiceItems(labels, heights.indexOf(prefs.maxHeight)) { dialog, i -> prefs.maxHeight = heights[i]; dialog.dismiss() }
            .show()
    }

    private fun logout() {
        MaterialAlertDialogBuilder(this).setTitle(R.string.logout).setMessage(R.string.logout_confirm)
            .setPositiveButton(R.string.logout) { _, _ ->
                val api = WhopApi.of(this)
                io.execute { runCatching { api.revoke() } }
                WebStorage.getInstance().deleteAllData()
                CookieManager.getInstance().removeAllCookies { web.clearHistory(); web.loadUrl(HOME) }
            }
            .setNegativeButton(R.string.cancel, null).show()
    }

    private companion object {
        const val HOME = "https://whop.com/"
        const val DASHBOARD = "https://whop.com/dashboard/developer"
        val ORIGINS = setOf("https://whop.com", "https://*.whop.com")
        const val WATCHER = """
            (() => {
              const seen = new Set();
              const report = u => {
                if (typeof u === 'string' && /^https:[^\s]+\.m3u8(\?|$)/i.test(u) && !seen.has(u)) { seen.add(u); cursuriOffline.postMessage(u); }
              };
              try { new PerformanceObserver(l => l.getEntries().forEach(e => report(e.name))).observe({ type: 'resource', buffered: true }); } catch (e) {}
              for (const ev of ['loadstart', 'play']) document.addEventListener(ev, e => report(e.target && e.target.currentSrc), true);
            })();
        """
    }
}
