package ro.cursurioffline.app

import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.*
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import java.io.File
import java.time.OffsetDateTime
import java.util.concurrent.CopyOnWriteArrayList

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = android.app.Application::class)
class CourseTest {
    @get:Rule val tmp = TemporaryFolder()
    private val server = MockWebServer()
    private val hits = CopyOnWriteArrayList<RecordedRequest>()
    @Volatile private var routes: Map<String, () -> MockResponse> = emptyMap()
    private var tokens: Tokens? = Tokens("a1", "r1", Long.MAX_VALUE)

    @Before fun up() {
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                hits += request
                return routes[request.path!!.substringBefore('?')]?.invoke() ?: MockResponse().setResponseCode(404)
            }
        }
        server.start()
    }
    @After fun down() = server.shutdown()

    private fun api() = WhopApi("app_x", { tokens }, { tokens = it }, server.url("/api").toString(), server.url("/oauth").toString(), 1)
    private fun json(s: String): () -> MockResponse = { MockResponse().setBody(s.trimIndent()) }
    private fun lessons(vararg n: Int) = n.joinToString(",") { """{"id":"lesn_$it","order":$it,"title":"L$it"}""" }
    private fun course(extra: String = "") = json("""{"id":"cors_1","title":"Curs: test/1","total_duration_seconds":4000,"started_at":"2026-01-01T00:00:00Z",
        "chapters":[{"id":"c2","order":1,"title":"Doi","lessons":[${lessons(3, 4)}]},{"id":"c1","order":0,"title":"Unu","lessons":[${lessons(2, 1)}]}]$extra}""")

    @Test fun findsCourseInAddress() {
        assertEquals(CourseRef("cors_Ab1", "exp_9z"), CourseRef.parse("https://whop.com/firma/exp_9z/app/courses/cors_Ab1/lessons/lesn_7/?x=1"))
        assertEquals(CourseRef(null, "exp_AbCdEf12345678"), CourseRef.parse("https://whop.com/joined/firma/curs-bun-AbCdEf12345678/app/"))
        listOf(null, "https://whop.com/", "https://evil.com/exp_9z/app/", "https://evil.com/?u=https://whop.com/exp_9z", "http://whop.com/exp_9z").forEach { assertNull(it, CourseRef.parse(it)) }
    }

    @Test fun plansWholeCourseInOrder() {
        routes = mapOf("/api/courses/cors_1" to course())
        val plan = CoursePlan.build(api().course("cors_1"), emptyMap())
        assertEquals(listOf("lesn_1", "lesn_2", "lesn_3", "lesn_4"), plan.map { it.id })
        assertEquals("Curs test 1/01 - Unu", plan[0].folder)
        assertEquals("02 - L4", plan[3].name)
        assertEquals("Bearer a1", hits[0].getHeader("Authorization"))
        assertEquals(LessonSource.Api("lesn_1", "2026-01-01T00:00:00Z"), LessonSource.parse(plan[0].lesson!!))
    }

    @Test fun respectsCreatorOrder() {
        routes = mapOf("/api/courses/cors_1" to course(""","require_completing_lessons_in_order":true,"completed_lessons_count":1,"resume_lesson":{"id":"lesn_2"}"""))
        val c = api().course("cors_1")
        assertEquals(listOf("lesn_1", "lesn_2"), CoursePlan.build(c, emptyMap()).map { it.id })
        assertEquals(2, c.lockedByOrder)
        routes = mapOf("/api/courses/cors_1" to course(""","require_completing_lessons_in_order":true,"completed_lessons_count":4,"resume_lesson":{"id":"lesn_1"}"""))
        assertEquals(4, CoursePlan.build(api().course("cors_1"), emptyMap()).size)
    }

    @Test fun respectsUnlockDate() {
        val now = OffsetDateTime.parse("2026-01-05T00:00:00Z")
        val l = Lesson("x", "", emptyList(), unlockDays = 7)
        assertEquals(OffsetDateTime.parse("2026-01-08T00:00:00Z"), assertThrows(LockedException::class.java) { l.checkUnlocked("2026-01-01T00:00:00.000Z", now) }.on)
        assertNull(assertThrows(LockedException::class.java) { l.checkUnlocked(null, now) }.on)
        l.checkUnlocked("2025-12-01T00:00:00Z", now)
        l.copy(unlockDays = 0).checkUnlocked(null, now)
        l.copy(unlockDays = null).checkUnlocked(null, now)
    }

    @Test fun pagesThroughCourses() {
        var n = 0
        routes = mapOf("/api/courses" to {
            MockResponse().setBody(if (n++ == 0) """{"data":[{"id":"cors_1","title":"A"}],"page_info":{"has_next_page":true,"end_cursor":"c+1"}}"""
            else """{"data":[{"id":"cors_2","title":null}],"page_info":{"has_next_page":false,"end_cursor":"x"}}""")
        })
        assertEquals(listOf("cors_1" to "A", "cors_2" to "cors_2"), api().courses("exp_1"))
        assertEquals("c+1", hits[1].requestUrl!!.queryParameter("after"))
    }

    @Test fun readsLesson() {
        routes = mapOf("/api/course_lessons/lesn_1" to json("""{"id":"lesn_1","title":"T","content":"Salut","days_from_course_start_until_unlock":null,
            "main_pdf":{"id":"1","filename":"a.pdf","url":"https://x/a","content_type":"application/pdf"},"attachments":[{"id":"2","filename":null,"url":"https://x/b","content_type":"image/png"},{"id":"3","filename":"n","url":null}],
            "video_asset":{"signed_playback_id":"abc","signed_video_playback_token":"t.o=k","playback_id":null},"embed_type":"youtube","embed_id":"yt1",
            "assessment_questions":[{"order":0,"question_text":"Q?","options":[{"order":1,"option_text":"B"},{"order":0,"option_text":"A"}]}]}"""))
        val l = api().lesson("lesn_1")
        assertEquals("https://stream.mux.com/abc.m3u8?token=t.o%3Dk", l.videoUrl)
        assertEquals("https://www.youtube.com/watch?v=yt1", l.embedUrl)
        assertEquals(listOf("https://x/a", "https://x/b"), l.files.map { it.url })
        assertEquals(listOf("A", "B"), l.questions[0].options)
        assertNull(l.unlockDays)
        assertFalse(l.videoMissing)
        routes = mapOf("/api/course_lessons/lesn_1" to json("""{"title":"T","content":null,"attachments":[],"video_asset":{"signed_playback_id":"abc","signed_video_playback_token":null}}"""))
        assertTrue(api().lesson("lesn_1").videoMissing)
    }

    @Test fun refreshesTokenOnceAndKeepsRotatedOne() {
        var ok = false
        routes = mapOf(
            "/api/courses/cors_1" to { if (ok) course()() else MockResponse().setResponseCode(401) },
            "/oauth/token" to { ok = true; MockResponse().setBody("""{"access_token":"a2","refresh_token":"r2","expires_in":3600}""") },
        )
        api().course("cors_1")
        assertEquals("a2" to "r2", tokens!!.access to tokens!!.refresh)
        val sent = JSONObject(hits[1].body.readUtf8())
        assertEquals("r1", sent.getString("refresh_token"))
        assertEquals("app_x", sent.getString("client_id"))
        assertEquals("Bearer a2", hits[2].getHeader("Authorization"))
    }

    @Test fun mapsErrors() {
        routes = mapOf("/oauth/token" to { MockResponse().setResponseCode(400) }, "/api/courses/a" to { MockResponse().setResponseCode(401) }, "/api/courses/b" to { MockResponse().setResponseCode(403) })
        assertThrows(AccessException::class.java) { api().course("b") }
        assertThrows(AuthException::class.java) { api().course("a") }
        assertNull("un token refuzat nu se păstrează", tokens)
        var n = 0
        tokens = Tokens("a", null, Long.MAX_VALUE)
        routes = mapOf("/api/courses/cors_1" to { if (n++ < 2) MockResponse().setResponseCode(429) else course()() })
        assertEquals(4, CoursePlan.build(api().course("cors_1"), emptyMap()).size)
    }

    @Test fun pkceMatchesSpec() {
        // RFC 7636, anexa B
        val u = Pkce("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "st").authorizeUrl("app_x")
        assertTrue(u, u.contains("code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"))
        assertTrue(u.contains("redirect_uri=http%3A%2F%2Flocalhost%3A3000%2Fcallback") && u.contains("scope=openid+courses%3Aread") && u.contains("state=st"))
        assertTrue(Pkce().verifier.length in 43..128)
    }

    private val out = LinkedHashMap<String, String>()
    private fun saver(video: (String) -> Output = { Output("v", "v") }) = LessonSaver(
        Http(retryDelayMs = 1), tmp.root, { f, n -> out[n] = f.readText(Charsets.ISO_8859_1); Output(n, "u:$n") }, video,
    )

    @Test fun savesTextLinksFilesAndVideo() {
        val png = "\u0089PNG....."
        routes = mapOf(
            "/a" to { MockResponse().setBody("%PDF-1") }, "/b" to { MockResponse().setBody("%PDF-2") }, "/lipsa" to { MockResponse().setResponseCode(403) },
            "/img.png" to { MockResponse().setBody(okio.Buffer().write(png.toByteArray(Charsets.ISO_8859_1))) },
        )
        fun u(p: String) = server.url(p).toString()
        val l = Lesson(
            "Titlu <1>", "Vezi [ghidul](https://exemplu.ro/ghid) și https://alt.ro/x\n\n<script>alert(1)</script>\n\n[rău](javascript:alert(1))\n\n| a | b |\n|---|---|\n| 1 | 2 |",
            listOf(RemoteFile("fișă.PDF", u("/a"), null), RemoteFile("fișă.pdf", u("/b"), null), RemoteFile("dispărut.zip", u("/lipsa"), null)),
            videoUrl = "v1", embedUrl = "https://www.youtube.com/watch?v=q", questions = listOf(Question("De ce?", listOf("Da", "Nu"))),
        )
        val videos = mutableListOf<String>()
        val saved = mutableListOf<Output>()
        val failed = saver { videos += it; if (it == "v1") throw ExpiredException(); Output("v.mp4", "v") }
            .run("01 - Titlu", { l.copy(videoUrl = if (videos.isEmpty()) "v1" else "v2") }) { saved += it }
        assertEquals(listOf("01 - Titlu - dispărut.zip"), failed)
        assertEquals(listOf("01 - Titlu - fișă.pdf", "01 - Titlu - fișă (2).pdf", "01 - Titlu.html", "v.mp4"), saved.map { it.name })
        assertEquals(listOf("v1", "v2"), videos)
        val html = String(out["01 - Titlu.html"]!!.toByteArray(Charsets.ISO_8859_1))
        for (s in listOf("<h1>Titlu &lt;1&gt;</h1>", "href=\"https://exemplu.ro/ghid\"", "href=\"https://alt.ro/x\"", "youtube.com/watch?v=q", "<table>", "De ce?", "<li>Nu</li>", "fișă (2).pdf", "default-src 'none'"))
            assertTrue("lipsește $s", html.contains(s))
        assertFalse(html.contains("href=\"javascript"))
        assertTrue(tmp.root.listFiles()!!.isEmpty())
        File("build/lectie.html").writeText(html)
    }

    @Test fun embedsImagesAndRejectsWebPageAsFile() {
        routes = mapOf("/f" to { MockResponse().setBody("<!DOCTYPE html><html>login") })
        val http = "https://exemplu.ro/i.png"
        val html = LessonPage.render(Lesson("x", "![poza]($http)", emptyList()), emptyList()) { if (it == http) "data:image/png;base64,AAAA" else null }
        assertTrue(html, html.contains("src=\"data:image/png;base64,AAAA\""))
        assertEquals(listOf("01 - f.pdf"), saver().run("01", { Lesson("x", "", listOf(RemoteFile("f.pdf", server.url("/f").toString(), null))) }) {})
        assertEquals(listOf("https://x.ro/a.pdf?k=1"), LessonPage.linkedFiles("[a](https://x.ro/a.pdf?k=1) [b](https://x.ro/pagina) [c](http://x.ro/c.pdf)"))
    }

    @Test fun videoOnlyLessonHasNoPage() {
        saver().run("01", { Lesson("x", "", emptyList(), videoUrl = "v") }) {}
        assertTrue(out.isEmpty())
    }

    @Test fun namesFitFileSystem() {
        assertTrue(safeName("ș".repeat(300), "x").toByteArray().size <= 100)
        assertEquals("x", safeName(" ../ ", "x").ifEmpty { "x" })
        val n = LessonSaver.unique("01 - A", RemoteFile("../../e vil?.pdf", "https://x/y", null), emptySet())
        assertFalse(n, n.contains('/') || n.contains('?'))
        assertEquals("L - y z.pdf", LessonSaver.unique("L", RemoteFile(null, "https://x/y%20z.pdf?t=1", null), emptySet()))
        assertEquals("L - y.pdf", LessonSaver.unique("L", RemoteFile(null, "https://x/y", "application/pdf"), emptySet()))
    }

    @Test fun storeKeepsLessonsAcrossRestart() {
        val c = RuntimeEnvironment.getApplication()
        DownloadStore.init(c)
        val page = LessonSource.Page(Lesson("T", "text", listOf(RemoteFile("a.pdf", "https://x/a", null)))).toJson()
        DownloadStore.put(Download("lesn_1", "", mapOf("Referer" to "r"), "n", "f/g", State.DONE, lesson = page, outputs = listOf(Output("n.html", "content://1"))))
        DownloadStore.init(c)
        val d = DownloadStore["lesn_1"]!!
        assertEquals("content://1", d.outputs.single().uri)
        assertEquals("a.pdf", (LessonSource.parse(d.lesson!!) as LessonSource.Page).lesson.files.single().name)
    }

    @Test fun httpKeepsCookiesPerSite() {
        val other = MockWebServer().apply { enqueue(MockResponse().setBody("ok")); start() }
        routes = mapOf("/r" to { MockResponse().setResponseCode(302).setHeader("Location", other.url("/z").toString()) })
        val port = server.port
        assertEquals("ok", Http(cookies = { if (it.contains(":$port/")) "s=1" else null }, retryDelayMs = 1).get(server.url("/r").toString()) { it.inputStream.bufferedReader().readText() })
        assertEquals("s=1", hits.single().getHeader("Cookie"))
        assertNull(other.takeRequest().getHeader("Cookie"))
        other.shutdown()
    }
}
