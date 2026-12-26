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
}

/** Nume sigur pentru fișier sau folder pe stocarea Android. */
fun safeName(raw: String, fallback: String): String = raw
    .replace(Regex("""[\\/:*?"<>|\p{Cntrl}]"""), " ")
    .replace(Regex("""\s+"""), " ")
    .trim(' ', '.')
    .take(100).trim(' ', '.')
    .ifEmpty { fallback }
