package ro.cursurioffline.app

/** Cuprinsul cursului ca listă de descărcări: Whop/<curs>/<NN - capitol>/<NN - lecție>. */
object CoursePlan {
    fun folder(c: Course) = safeName(c.title, "Curs")

    fun build(c: Course, headers: Map<String, String>): List<Download> = c.chapters.flatMapIndexed { i, chapter ->
        val folder = folder(c) + "/" + safeName("%02d - %s".format(i + 1, chapter.title), "Capitol")
        chapter.lessons.mapIndexed { j, l ->
            Download(
                l.id, "", headers, safeName("%02d - %s".format(j + 1, l.title), "Lecție"), folder,
                lesson = LessonSource.Api(l.id, c.startedAt).toJson(),
            )
        }
    }
}
