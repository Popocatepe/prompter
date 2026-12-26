package ro.cursurioffline.app

import org.json.JSONException
import org.json.JSONObject
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Base64

class AuthException : IOException("Autorizare expirată")
class AccessException : IOException("Fără acces")

data class LessonRef(val id: String, val title: String)
data class Chapter(val title: String, val lessons: List<LessonRef>)
data class Course(
    val id: String, val title: String, val chapters: List<Chapter>, val durationSeconds: Long, val startedAt: String?,
    /** Cursul cere parcurgerea în ordine, iar unele lecții nu sunt încă deschise pentru utilizator. */
    val lockedByOrder: Int,
)
data class RemoteFile(val name: String?, val url: String, val mime: String?)
data class Question(val text: String, val options: List<String>)
data class Lesson(
    val title: String, val markdown: String, val files: List<RemoteFile>, val videoUrl: String? = null, val embedUrl: String? = null,
    val questions: List<Question> = emptyList(), val unlockDays: Int? = null,
    /** Lecția are un video găzduit, dar Whop nu a dat un link de redare. */
    val videoMissing: Boolean = false,
)
data class Tokens(val access: String, val refresh: String?, val expiresAt: Long)

/** Unde se află cursul, dedus din adresa paginii deschise. */
data class CourseRef(val courseId: String?, val experienceId: String?) {
    companion object {
        fun parse(url: String?): CourseRef? {
            val path = url?.substringBefore('?')?.takeIf { Regex("""^https://([a-z0-9-]+\.)*whop\.com/""").containsMatchIn(it) } ?: return null
            val course = Regex("""\bcors_[A-Za-z0-9]+""").find(path)?.value
            val exp = Regex("""\bexp_[A-Za-z0-9]+""").find(path)?.value
                ?: Regex("""/[^/]*-([A-Za-z0-9]{12,16})/app(/|$)""").find(path)?.let { "exp_" + it.groupValues[1] }
            return if (course == null && exp == null) null else CourseRef(course, exp)
        }
    }
}

/** OAuth 2.1 + PKCE, client public (fără secret). https://docs.whop.com/developer/guides/oauth */
class Pkce(val verifier: String = random(48), val state: String = random(24), private val nonce: String = random(24)) {
    fun authorizeUrl(clientId: String): String {
        val challenge = B64.encodeToString(MessageDigest.getInstance("SHA-256").digest(verifier.toByteArray()))
        return WhopApi.OAUTH + "/authorize?" + mapOf(
            "response_type" to "code", "client_id" to clientId, "redirect_uri" to WhopApi.REDIRECT, "scope" to WhopApi.SCOPE,
            "state" to state, "nonce" to nonce, "code_challenge" to challenge, "code_challenge_method" to "S256",
        ).entries.joinToString("&") { (k, v) -> k + "=" + URLEncoder.encode(v, "UTF-8") }
    }

    private companion object {
        val B64: Base64.Encoder = Base64.getUrlEncoder().withoutPadding()
        fun random(n: Int): String = B64.encodeToString(ByteArray(n).also { SecureRandom().nextBytes(it) })
    }
}

/** Client pentru API-ul oficial Whop, doar citire: https://docs.whop.com/api-reference */
class WhopApi(
    private val clientId: String,
    private val load: () -> Tokens?,
    private val store: (Tokens?) -> Unit,
    private val api: String = API,
    private val oauth: String = OAUTH,
    private val retryDelayMs: Long = 2000,
) {
    fun exchange(code: String, verifier: String) = store(
        token(JSONObject().put("grant_type", "authorization_code").put("code", code).put("redirect_uri", REDIRECT).put("code_verifier", verifier)),
    )

    fun revoke() {
        val refresh = load()?.refresh
        store(null)
        if (refresh != null) call("$oauth/revoke", JSONObject().put("token", refresh).put("client_id", clientId), null)
    }

    /** Cursurile dintr-o secțiune Whop: id și titlu. */
    fun courses(experienceId: String): List<Pair<String, String>> {
        val out = mutableListOf<Pair<String, String>>()
        var after = ""
        do {
            val page = get("/courses?first=50&experience_id=${enc(experienceId)}$after")
            page.getJSONArray("data").objects().forEach { out += it.getString("id") to (it.text("title") ?: it.getString("id")) }
            val info = page.optJSONObject("page_info")
            val cursor = info?.text("end_cursor")
            after = if (info?.optBoolean("has_next_page") == true && cursor != null) "&after=" + enc(cursor) else ""
        } while (after.isNotEmpty())
        return out
    }

    fun course(id: String): Course {
        val o = get("/courses/" + enc(id))
        var chapters = o.getJSONArray("chapters").objects().sortedBy { it.optInt("order") }.map { c ->
            Chapter(c.getString("title"), c.getJSONArray("lessons").objects().sortedBy { it.optInt("order") }.map { LessonRef(it.getString("id"), it.getString("title")) })
        }
        // Respectă regula creatorului: în ordine înseamnă doar până la prima lecție neterminată.
        val all = chapters.flatMap { it.lessons }
        val resume = o.optJSONObject("resume_lesson")?.text("id")
        var locked = 0
        if (o.optBoolean("require_completing_lessons_in_order") && o.optInt("completed_lessons_count") < all.size) {
            val open = all.take(all.indexOfFirst { it.id == resume }.coerceAtLeast(0) + 1).toSet()
            locked = all.size - open.size
            chapters = chapters.map { c -> c.copy(lessons = c.lessons.filter { it in open }) }
        }
        return Course(o.getString("id"), o.text("title") ?: "Curs", chapters, o.optLong("total_duration_seconds"), o.text("started_at"), locked)
    }

    fun lesson(id: String): Lesson {
        val o = get("/course_lessons/" + enc(id))
        fun file(f: JSONObject) = f.text("url")?.let { RemoteFile(f.text("filename"), it, f.text("content_type")) }
        val files = listOfNotNull(o.optJSONObject("main_pdf")?.let(::file)) + (o.optJSONArray("attachments")?.objects().orEmpty().mapNotNull(::file))
        val video = o.optJSONObject("video_asset")?.let { v ->
            val signed = v.text("signed_playback_id")
            val token = v.text("signed_video_playback_token")
            val public = v.text("playback_id")
            when {
                signed != null && token != null -> "$MUX/$signed.m3u8?token=" + enc(token)
                public != null -> "$MUX/$public.m3u8"
                else -> null
            }
        }
        val embed = o.text("embed_id")?.let {
            when (o.text("embed_type")) { "youtube" -> "https://www.youtube.com/watch?v=$it"; "loom" -> "https://www.loom.com/share/$it"; else -> null }
        }
        val questions = o.optJSONArray("assessment_questions")?.objects().orEmpty().sortedBy { it.optInt("order") }.map { q ->
            Question(q.text("question_text").orEmpty(), q.optJSONArray("options")?.objects().orEmpty().sortedBy { it.optInt("order") }.mapNotNull { it.text("option_text") })
        }
        val days = if (o.isNull("days_from_course_start_until_unlock")) null else o.optInt("days_from_course_start_until_unlock")
        return Lesson(
            o.getString("title"), o.text("content").orEmpty(), files.distinctBy { it.url }, video, embed, questions, days,
            videoMissing = video == null && o.optJSONObject("video_asset") != null,
        )
    }

    private fun get(path: String): JSONObject {
        var t = load() ?: throw AuthException()
        if (System.currentTimeMillis() > t.expiresAt - 60_000) t = refresh(t)
        return try { call(api + path, null, t.access) } catch (e: AuthException) { call(api + path, null, refresh(t).access) }
    }

    /** Tokenul de reînnoire e valabil o singură dată, deci noul set se salvează imediat. */
    private fun refresh(old: Tokens): Tokens = synchronized(LOCK) {
        load()?.takeIf { it.access != old.access }?.let { return it }
        val r = old.refresh ?: throw AuthException()
        try { token(JSONObject().put("grant_type", "refresh_token").put("refresh_token", r)).also(store) }
        catch (e: AuthException) { store(null); throw e }
    }

    private fun token(body: JSONObject): Tokens {
        val o = call("$oauth/token", body.put("client_id", clientId), null)
        return Tokens(o.getString("access_token"), o.text("refresh_token"), System.currentTimeMillis() + o.optLong("expires_in", 3600) * 1000)
    }

    private fun call(url: String, body: JSONObject?, bearer: String?): JSONObject {
        var last: IOException? = null
        repeat(4) { attempt ->
            if (attempt > 0) Thread.sleep(retryDelayMs * attempt)
            val c = URL(url).openConnection() as HttpURLConnection
            try {
                c.instanceFollowRedirects = false
                c.connectTimeout = 15_000
                c.readTimeout = 30_000
                c.setRequestProperty("Accept", "application/json")
                if (bearer != null) {
                    c.setRequestProperty("Authorization", "Bearer $bearer")
                    c.setRequestProperty("Api-Version-Date", "2026-12-23")
                }
                if (body != null) {
                    c.requestMethod = "POST"
                    c.doOutput = true
                    c.setRequestProperty("Content-Type", "application/json")
                    c.outputStream.use { it.write(body.toString().toByteArray()) }
                }
                val code = c.responseCode
                when {
                    code in 200..299 -> return JSONObject(c.inputStream.bufferedReader().readText().ifBlank { "{}" })
                    code == 401 || (body != null && code == 400) -> throw AuthException()
                    code == 403 || code == 404 -> throw AccessException()
                    code == 429 || code >= 500 -> last = IOException("Whop: HTTP $code")
                    else -> throw FatalHttpException(code)
                }
            } catch (e: JSONException) {
                throw IOException("Răspuns Whop neașteptat", e)
            } catch (e: IOException) {
                if (e is AuthException || e is AccessException || e is FatalHttpException) throw e
                last = e
            } finally {
                c.disconnect()
            }
        }
        throw last ?: IOException("Eroare de rețea")
    }

    companion object {
        const val API = "https://api.whop.com/api/v1"
        const val OAUTH = "https://api.whop.com/oauth"
        const val REDIRECT = "http://localhost:3000/callback"
        const val SCOPE = "openid courses:read"
        private const val MUX = "https://stream.mux.com"
        private val LOCK = Any()

        fun of(c: android.content.Context): WhopApi = Prefs(c).let { p -> WhopApi(p.clientId.orEmpty(), { p.tokens }, { p.tokens = it }) }
        private fun enc(s: String) = URLEncoder.encode(s, "UTF-8")
    }
}

private fun org.json.JSONArray.objects(): List<JSONObject> = (0 until length()).map { getJSONObject(it) }
private fun JSONObject.text(k: String): String? = if (isNull(k)) null else optString(k).ifBlank { null }
