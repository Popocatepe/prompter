# Cursuri Offline (Android)

Aplicație Android pentru uz personal: salvează pe telefon un curs Whop la care ai acces, cu video, text, linkuri și fișiere.

- Autentificarea are loc doar pe site-ul Whop, în WebView. Aplicația nu citește și nu trimite parola.
- **Tot cursul**: citește cuprinsul și lecțiile prin API-ul oficial Whop (OAuth, doar `courses:read`), apoi le descarcă pe rând.
- **Lecție cu lecție** (fără configurare): salvează ce se vede pe pagina deschisă de tine. Butoanele care descarcă fișiere fără un link vizibil trebuie apăsate manual.
- Respectă regulile creatorului: lecțiile cu dată de deschidere sau cu parcurgere în ordine nu sunt ocolite.
- Refuză fluxurile criptate sau DRM și transmisiunile live.
- Pentru video-urile YouTube sau Loom salvează linkul, nu fișierul.
- Necesită Android 10 sau mai nou.

## Rezultat

    Download/Whop/<curs>/<01 - capitol>/
        01 - Lecție.mp4                video
        01 - Lecție.html               text, imagini, lista de linkuri, întrebările din test
        01 - Lecție - fișă.pdf         atașamente și documente legate direct din text

„Tot cursul” rulat din nou adaugă doar lecțiile care lipsesc.

## Conectare la API, o singură dată

1. Pe https://whop.com/dashboard/developer creează o aplicație.
2. La Permissions adaugă `courses:read`.
3. La OAuth adaugă adresa `http://localhost:3000/callback`; tipul de client: Public.
4. În aplicația Android: meniu → Conexiunea la API-ul Whop → lipește ID-ul `app_…`.

ID-ul nu este secret. Tokenurile rămân în spațiul privat al aplicației și sunt revocate la deconectare.

## Drepturi

Descarcă doar conținut pentru care ai dreptul. Termenii Whop (https://whop.com/tos/) restricționează copierea și accesul automatizat; cere acordul creatorului. Nu redistribui fișierele.

## Compilare

    ./gradlew assembleRelease        # app/build/outputs/apk/release/app-release.apk
    ./gradlew testDebugUnitTest      # teste
    LIVE_HLS="<url.m3u8>" ./gradlew testDebugUnitTest   # și pe fluxuri HLS reale

E nevoie de JDK 17+ și Android SDK 36 (`ANDROID_HOME` sau `local.properties`).

## Structură

| Fișier | Rol |
|---|---|
| `MainActivity` | WebView, conectarea, detectarea video-ului, dialogurile |
| `WhopApi`, `CoursePlan` | cuprinsul și lecțiile prin API-ul oficial |
| `PageReader` | textul și fișierele din pagina deschisă |
| `LessonSaver`, `LessonPage` | fișiere, text ca HTML offline, video |
| `StreamDetector`, `Hls` | recunoașterea fluxurilor și parserul HLS |
| `Http`, `HlsDownloader` | reîncercări, segmente în paralel, reluare |
| `Remuxer`, `FrameBoundaryMuxer` | HLS → MP4 fără recodare |
| `DownloadService`, `DownloadStore` | coada, notificarea, lista salvată |

Cod original, scris pe baza documentației publice Whop, Mux și Android (RFC 8216).
