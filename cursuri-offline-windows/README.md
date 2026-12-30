# Cursuri Offline pentru Windows

Salvează pe calculator cursurile la care ești înscris pe o platformă Tutor LMS (WordPress) sau pe Whop și transcrie video-urile.
Scris în Rust. Un singur `.exe`, fără instalare.

## Platformă Tutor LMS

- Te loghezi cu contul tău. Parola merge doar către platformă și nu se salvează.
- Ia toate cursurile bifate, cu toate modulele. Fiecare modul are folderul lui, cu lecțiile numerotate:

```
Cursuri offline/
  Numele cursului/
    00 - Despre curs.html
    01 - Primul modul/
      01 - Titlul lecției.html                 text, imagini, linkuri
      01 - Titlul lecției.mp4                  video
      01 - Titlul lecției.m4a                  sunet
      01 - Titlul lecției - transcriere.txt    transcriere cu minutul la fiecare paragraf
      01 - Fișier - Fișa de lucru.pdf          fișierele lecției
```

- Documentele din playere și din linkurile lecției ajung în același folder: Google Drive (și foldere), Docs, Sheets și Slides (ca `docx`, `xlsx`, `pptx`), Dropbox,
  vizualizatoare Office sau orice link care duce la un fișier. Doar cele publice: nu folosește contul tău Google și nu ocolește documentele cu descărcarea oprită.
- Prezentările Google publicate doar ca pagină web devin PDF, câte o pagină pe slide. Textul lor intră și în pagina lecției, ca să poată fi căutat.
- Ia și lecțiile neparcurse, fără să le bifeze. Cele încă blocate apar în `00 - Probleme.txt`, cu motivul dat de platformă, și se adaugă la o rulare de după deschidere.
- Descarcă trei video-uri în paralel și transcrie pe măsură ce vin.
- Dacă îl oprești sau pică netul, la următoarea pornire continuă de unde a rămas.
- Ce nu s-a putut salva apare în fereastră și în `00 - Probleme.txt`.

## Whop

Aceleași funcții ca în aplicația Android din `cursuri-offline-android`, plus sunet și transcriere. Două moduri:

- **Tot cursul dintr-o dată**, prin API-ul oficial Whop, doar citire (`courses:read`). Lipești linkul cursului și ID-ul aplicației tale Whop
  (`app_…`, o singură dată; aplicația are nevoie de adresa OAuth `http://localhost:3000/callback`). Confirmi în browserul tău, aplicația nu vede parola.
  Conexiunea se păstrează criptată cu contul tău Windows și se revocă la „Deconectare”.
- **Lecție cu lecție**, fără configurare. Se deschide Edge sau Chrome cu un profil separat, te conectezi și deschizi lecțiile.
  Aplicația salvează ce deschizi: text, fișiere, video. Nu navighează și nu apasă nimic în locul tău. La final închizi browserul.
  Cât e deschis, programele de pe calculatorul tău se pot lega de acest browser (port local de depanare), deci folosește-l doar pentru curs.

Respectă ordinea și zilele de deschidere puse de creator. Refuză fluxurile criptate și cele live.
Fișierele stau în `Whop/<curs>/<NN - capitol>/`, cu aceleași nume ca pe Android: dacă copiezi folderul `Whop` de pe tabletă în folderul ales aici,
modul „Tot cursul” sare peste video-urile existente și face doar sunetul și transcrierea.

Regulile Whop (https://whop.com/tos/) limitează copierea și accesul automat. Cere acordul creatorului.

## Transcrierea

Două variante, alese în aplicație:

- **Pe internet**, cu [Deepgram](https://deepgram.com/pricing): laptopul nu e încărcat și nu se descarcă niciun model. E nevoie de un cont gratuit (fără card) și de o cheie API,
  care se păstrează criptată cu contul tău Windows. Pleacă doar sunetul, mono și comprimat, către serverele din UE, cu `mip_opt_out=true`: nu e păstrat după procesare și nu e folosit la antrenare.
  Patru transcrieri în paralel. Când se termină creditul, aplicația spune asta, iar restul se poate face pe laptop.
- **Pe laptop**, cu whisper.cpp: pe placa video dacă are Vulkan (AMD, Intel, NVIDIA), altfel pe procesor (cu AVX2).

La prima pornire se descarcă o singură dată uneltele (ffmpeg, modelul de transcriere; yt-dlp și Deno doar dacă lecțiile folosesc playere externe).
Fiecare este verificată cu suma de control și stă în `%LOCALAPPDATA%\CursuriOffline`.

## Ce nu face

- Nu ocolește lecțiile blocate, protecția DRM sau conturile altora.
- Nu pornește teste și nu bifează lecții ca terminate.

Materialele aparțin autorilor. Folosește-le personal și respectă regulile platformei.

## Compilare

Din Linux, cu `mingw-w64`, `glslc`, `libvulkan-dev`, `spirv-headers`, `libclang` și ținta Rust `x86_64-pc-windows-gnu`:

```
CURSURI_ADRESA=https://platforma-ta.ro/dashboard/courses/ ./windows/build.sh
```

`CURSURI_ADRESA` e opțională: completează din start adresa platformei. Teste: `cargo test`.
Fără fereastră: `CURSURI_PAROLA=... CursuriOffline --consola <adresă> <utilizator> <folder> [rapid]`.
Pentru Whop: `CursuriOffline --whop <app_id> <link> <folder> [rapid]` sau `--whop-lectii <curs> <capitol> <folder> [rapid]`.
Cu `internet` în loc de `rapid` transcrie cu Deepgram, cu cheia din `CURSURI_DEEPGRAM` sau cu cea salvată în fereastră.
