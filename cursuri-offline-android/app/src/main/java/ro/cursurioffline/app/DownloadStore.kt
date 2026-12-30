package ro.cursurioffline.app

import android.content.Context
import android.os.Handler
import android.os.Looper
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

enum class State { QUEUED, RUNNING, MUXING, DONE, FAILED, CANCELLED }

data class Download(
    val id: String,
    val url: String,
    val headers: Map<String, String>,
    val name: String,
    val folder: String,
    val state: State = State.QUEUED,
    val progress: Int = 0,
    val message: String? = null,
    val uri: String? = null,
    /** Lecție întreagă (text, fișiere, video), vezi [LessonSource]. Null = doar video-ul de la [url]. */
    val lesson: String? = null,
    val outputs: List<Output> = emptyList(),
) {
    val active get() = state == State.QUEUED || state == State.RUNNING || state == State.MUXING
}

/** Lista descărcărilor, păstrată pe disc. Sigur din orice fir; ascultătorii sunt chemați pe firul principal. */
object DownloadStore {
    private lateinit var file: File
    private val main by lazy { Handler(Looper.getMainLooper()) }
    private val items = LinkedHashMap<String, Download>()
    private val listeners = mutableSetOf<() -> Unit>()

    @Synchronized
    fun init(context: Context) {
        file = File(context.filesDir, "downloads.json")
        items.clear()
        val saved = runCatching { JSONArray(file.readText()) }.getOrNull() ?: return
        for (i in 0 until saved.length()) {
            val d = runCatching { fromJson(saved.getJSONObject(i)) }.getOrNull() ?: continue
            // Procesul a murit în timpul lucrului: utilizatorul poate relua.
            items[d.id] = if (d.active) d.copy(state = State.FAILED, message = context.getString(R.string.err_interrupted)) else d
        }
    }

    @Synchronized fun all(): List<Download> = items.values.toList()
    @Synchronized operator fun get(id: String): Download? = items[id]
    @Synchronized fun nextQueued(): Download? = items.values.firstOrNull { it.state == State.QUEUED }

    fun put(d: Download) = putAll(listOf(d))

    @Synchronized
    fun putAll(list: List<Download>) {
        list.forEach { items[it.id] = it }
        save()
        notifyListeners()
    }

    @Synchronized
    fun update(id: String, change: (Download) -> Download) {
        val old = items[id] ?: return
        val new = change(old)
        if (new == old) return
        items[id] = new
        if (new.state != old.state || new.url != old.url || new.outputs != old.outputs) save()
        notifyListeners()
    }

    @Synchronized
    fun remove(id: String) {
        items.remove(id)
        save()
        notifyListeners()
    }

    fun listen(l: () -> Unit) { main.post { listeners += l; l() } }
    fun unlisten(l: () -> Unit) { main.post { listeners -= l } }
    private fun notifyListeners() { main.post { listeners.toList().forEach { it() } } }

    private fun save() {
        val tmp = File(file.path + ".tmp")
        tmp.writeText(JSONArray(items.values.map(::toJson)).toString())
        tmp.renameTo(file)
    }

    private fun toJson(d: Download) = JSONObject()
        .put("id", d.id).put("url", d.url).put("headers", JSONObject(d.headers)).put("name", d.name).put("folder", d.folder)
        .put("state", d.state.name).put("progress", d.progress).put("message", d.message).put("uri", d.uri)
        .put("lesson", d.lesson).put("outputs", JSONArray(d.outputs.map { JSONObject().put("name", it.name).put("uri", it.uri) }))

    private fun fromJson(o: JSONObject): Download {
        val h = o.getJSONObject("headers")
        val out = o.optJSONArray("outputs") ?: JSONArray()
        return Download(
            o.getString("id"), o.getString("url"), h.keys().asSequence().associateWith { h.getString(it) },
            o.getString("name"), o.getString("folder"), State.valueOf(o.getString("state")), o.getInt("progress"),
            o.optString("message").ifEmpty { null }, o.optString("uri").ifEmpty { null },
            o.optString("lesson").ifEmpty { null }, (0 until out.length()).map { i -> out.getJSONObject(i).let { Output(it.getString("name"), it.getString("uri")) } },
        )
    }
}
