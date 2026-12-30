package ro.cursurioffline.app

import org.commonmark.ext.autolink.AutolinkExtension
import org.commonmark.ext.gfm.tables.TablesExtension
import org.commonmark.node.AbstractVisitor
import org.commonmark.node.Code
import org.commonmark.node.Image
import org.commonmark.node.Link
import org.commonmark.node.Node
import org.commonmark.node.Text
import org.commonmark.parser.Parser
import org.commonmark.renderer.html.HtmlRenderer

/** Textul lecției ca o singură pagină HTML, citibilă offline: linkuri active, imagini incluse. */
object LessonPage {
    private val extensions = listOf(AutolinkExtension.create(), TablesExtension.create())
    private val parser = Parser.builder().extensions(extensions).build()
    private val renderer = HtmlRenderer.builder().extensions(extensions).sanitizeUrls(true).softbreak("<br>\n").build()

    fun isEmpty(l: Lesson) = l.markdown.isBlank() && l.embedUrl == null && l.questions.isEmpty() && l.files.isEmpty()

    private val DOCUMENT = Regex("""\.(pdf|docx?|xlsx?|pptx?|csv|txt|rtf|epub|zip|rar|7z|mp3|m4a|wav|psd|ai|fig|json)$""", RegexOption.IGNORE_CASE)

    /** Linkurile din text care duc direct la un document. */
    fun linkedFiles(markdown: String): List<String> {
        val out = LinkedHashSet<String>()
        parser.parse(markdown).accept(object : AbstractVisitor() {
            override fun visit(link: Link) {
                val path = link.destination.substringBefore('?').substringBefore('#')
                if (path.startsWith("https://") && DOCUMENT.containsMatchIn(path)) out += link.destination
                visitChildren(link)
            }
        })
        return out.toList()
    }

    /** [embedImage] întoarce imaginea ca data URI sau null, caz în care rămâne adresa originală. */
    fun render(l: Lesson, savedFiles: List<String>, embedImage: (String) -> String?): String {
        val doc = parser.parse(l.markdown)
        val links = LinkedHashMap<String, String>()
        doc.accept(object : AbstractVisitor() {
            override fun visit(link: Link) {
                if (link.destination.startsWith("http")) links.putIfAbsent(link.destination, plain(link).ifBlank { link.destination })
                visitChildren(link)
            }
            override fun visit(image: Image) {
                if (image.destination.startsWith("https://")) embedImage(image.destination)?.let { image.destination = it }
                visitChildren(image)
            }
        })
        l.embedUrl?.let { links[it] = "Video extern" }

        return buildString {
            append("<!DOCTYPE html><html lang=\"ro\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">")
            // Conținutul vine de la altcineva: fără scripturi.
            append("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src https: data:; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'\">")
            append("<title>${esc(l.title)}</title><style>$CSS</style></head><body><h1>${esc(l.title)}</h1>\n")
            append(renderer.render(doc))
            if (l.questions.isNotEmpty()) {
                append("<h2>Întrebări</h2><ol>")
                l.questions.forEach { q ->
                    append("<li>${esc(q.text)}")
                    if (q.options.isNotEmpty()) append(q.options.joinToString("", "<ul>", "</ul>") { "<li>${esc(it)}</li>" })
                    append("</li>")
                }
                append("</ol>")
            }
            if (links.isNotEmpty()) {
                append("<h2>Linkuri</h2><ul>")
                links.forEach { (url, text) ->
                    append("<li><a href=\"${esc(url)}\">${esc(text)}</a>")
                    if (text != url) append("<br><small>${esc(url)}</small>")
                    append("</li>")
                }
                append("</ul>")
            }
            if (savedFiles.isNotEmpty()) append(savedFiles.joinToString("", "<h2>Fișiere salvate lângă această pagină</h2><ul>", "</ul>") { "<li>${esc(it)}</li>" })
            append("</body></html>")
        }
    }

    private fun plain(n: Node): String = buildString {
        n.accept(object : AbstractVisitor() {
            override fun visit(text: Text) { append(text.literal) }
            override fun visit(code: Code) { append(code.literal) }
        })
    }

    private fun esc(s: String) = s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;").replace("\"", "&quot;")

    private const val CSS = "body{font:17px/1.6 sans-serif;max-width:42em;margin:0 auto;padding:20px;color:#1b1b1b;background:#fff;overflow-wrap:break-word}" +
        "h1{font-size:1.5em;line-height:1.25}h2{font-size:1.2em;margin-top:1.8em}a{color:#0b6e4f}img{max-width:100%;height:auto}" +
        "pre{overflow-x:auto}table{border-collapse:collapse;display:block;overflow-x:auto}td,th{border:1px solid #bbb;padding:6px 8px}small{color:#666}" +
        "@media(prefers-color-scheme:dark){body{color:#e6e6e6;background:#121212}a{color:#7ed9b5}small{color:#aaa}}"
}
