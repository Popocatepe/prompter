# Cursuri Offline (Android)

Aplicație Android pentru uz personal: te autentifici pe Whop, deschizi o lecție la care ai acces și o salvezi ca MP4 în `Download/Whop/<curs>/`.

- Autentificarea are loc doar pe site-ul Whop, în WebView. Aplicația nu citește și nu trimite parola.
- Nu parcurge cursul singură: vede doar video-urile pe care le deschizi tu.
- Refuză fluxurile criptate sau DRM și transmisiunile live.
- Nu acoperă lecțiile găzduite pe YouTube.
- Necesită Android 10 sau mai nou.

Descarcă doar conținut pentru care ai dreptul. Termenii Whop (https://whop.com/tos/) restricționează copierea și accesul automatizat; cere acordul creatorului. Nu redistribui fișierele.

## Compilare

    ./gradlew assembleRelease        # app/build/outputs/apk/release/app-release.apk
    ./gradlew testDebugUnitTest      # teste
    LIVE_HLS="<url.m3u8>" ./gradlew testDebugUnitTest   # și pe fluxuri HLS reale

E nevoie de JDK 17+ și Android SDK 36 (`ANDROID_HOME` sau `local.properties`).

## Structură

| Fișier | Rol |
|---|---|
| `MainActivity` | WebView, detectarea video-ului, dialogul de salvare |
| `StreamDetector`, `Hls` | recunoașterea fluxurilor și parserul HLS |
| `HlsDownloader` | segmente în paralel, reîncercări, reluare |
| `Remuxer`, `FrameBoundaryMuxer` | HLS → MP4 fără recodare |
| `DownloadService`, `DownloadStore` | coada, notificarea, lista salvată |

Cod original, scris pe baza documentației publice Whop, Mux și Android (RFC 8216).
