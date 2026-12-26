package ro.cursurioffline.app

import android.app.Application
import android.content.Context

class App : Application() {
    override fun onCreate() {
        super.onCreate()
        DownloadStore.init(this)
    }
}

/** Setări simple, persistente. */
class Prefs(context: Context) {
    private val p = context.getSharedPreferences("prefs", Context.MODE_PRIVATE)
    var maxHeight: Int
        get() = p.getInt("maxHeight", 1080)
        set(v) = p.edit().putInt("maxHeight", v).apply()
    var auto: Boolean
        get() = p.getBoolean("auto", false)
        set(v) = p.edit().putBoolean("auto", v).apply()
    var folder: String?
        get() = p.getString("folder", null)
        set(v) = p.edit().putString("folder", v).apply()
    /** ID-ul public al aplicației Whop create de utilizator; nu e secret. */
    var clientId: String?
        get() = p.getString("clientId", null)
        set(v) = p.edit().putString("clientId", v).apply()
    var tokens: Tokens?
        get() = p.getString("access", null)?.let { Tokens(it, p.getString("refresh", null), p.getLong("expires", 0)) }
        // commit: tokenul vechi de reînnoire nu mai e valabil, deci cel nou trebuie să fie pe disc.
        set(v) { p.edit().putString("access", v?.access).putString("refresh", v?.refresh).putLong("expires", v?.expiresAt ?: 0).commit() }
}

/** Nume sigur pentru fișier sau folder pe stocarea Android. */
fun safeName(raw: String, fallback: String): String = raw
    .replace(Regex("""[\\/:*?"<>|\p{Cntrl}]"""), " ")
    .replace(Regex("""\s+"""), " ")
    .trim(' ', '.')
    .let { s -> var n = minOf(s.length, 100); while (s.take(n).toByteArray().size > 100) n--; s.take(n).trimEnd(Char::isHighSurrogate) }
    .trim(' ', '.')
    .ifEmpty { fallback }
