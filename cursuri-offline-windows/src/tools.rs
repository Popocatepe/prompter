//! Uneltele de care are nevoie aplicația: ffmpeg, modelul de transcriere și, doar la nevoie, yt-dlp și Deno.
//! Se descarcă o singură dată și sunt verificate cu suma de control.
use crate::net::{Net, check};
use anyhow::{Context, Result, anyhow, bail};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FFMPEG: (&str, &str) = ("https://github.com/GyanD/codexffmpeg/releases/download/8.0/ffmpeg-8.0-essentials_build.zip", "647e467caf82b9fa200a562769b5ff4d736aaf725804ed2c64ea9752106fa569");
const DENO: (&str, &str) = ("https://github.com/denoland/deno/releases/download/v2.5.6/deno-x86_64-pc-windows-msvc.zip", "1327356cd63e23d0da7d11d5f5ca6b45902b1b62ee2debd4fbbd0aad2aab9786");
const YTDLP: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/";
const VAD: (&str, &str) = ("https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin", "29940d98d42b91fbd05ce489f3ecf7c72f0a42f027e4875919a28fb4c04ea2cf");

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Quality { Best, Fast }
impl Quality {
    fn model(self) -> (&'static str, &'static str) {
        match self {
            Quality::Best => ("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin", "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2"),
            Quality::Fast => ("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin", "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb"),
        }
    }
}

pub fn home() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share"))).unwrap_or_else(std::env::temp_dir);
    base.join("CursuriOffline")
}

pub type Report<'a> = &'a (dyn Fn(&str, f32) + Sync);

pub struct Tools {
    net: Net,
    pub ffmpeg: PathBuf,
    pub model: PathBuf,
    pub vad: PathBuf,
    player: Mutex<Option<(PathBuf, Option<PathBuf>)>>,
}

fn fetch(net: &Net, (url, sha): (&str, &str), dest: &Path, what: &str, cancel: &AtomicBool, report: Report) -> Result<()> {
    if dest.exists() { return Ok(()) }
    report(what, 0.0);
    net.verified(url, sha, dest, cancel, &|d, t| report(what, if t > 0 { d as f32 / t as f32 } else { 0.0 }))
        .with_context(|| format!("Nu am putut descărca: {what}"))
}

fn fetch_exe(net: &Net, zip: (&str, &str), name: &str, what: &str, cancel: &AtomicBool, report: Report) -> Result<PathBuf> {
    let exe = home().join(name);
    if exe.exists() { return Ok(exe) }
    let archive = home().join(format!("{name}.zip"));
    fetch(net, zip, &archive, what, cancel, report)?;
    let mut z = zip::ZipArchive::new(fs::File::open(&archive)?)?;
    let inner = z.file_names().filter_map(|n| n.ok()).map(|n| n.into_owned()).find(|n| n == name || n.ends_with(&format!("/{name}"))).ok_or_else(|| anyhow!("Arhiva {name} e incompletă"))?;
    let tmp = crate::names::with_suffix(&exe, ".nou");
    std::io::copy(&mut z.by_name(&inner)?, &mut fs::File::create(&tmp)?)?;
    fs::rename(&tmp, &exe)?;
    drop(z);
    let _ = fs::remove_file(archive);
    Ok(exe)
}

impl Tools {
    /// `quality` e modelul pentru transcrierea pe calculator.
    pub fn prepare(net: &Net, quality: Option<Quality>, cancel: &AtomicBool, report: Report) -> Result<Tools> {
        fs::create_dir_all(home())?;
        let ffmpeg = if cfg!(windows) { fetch_exe(net, FFMPEG, "ffmpeg.exe", "Pregătesc: convertorul audio (100 MB, o singură dată)", cancel, report)? } else { "ffmpeg".into() };
        let vad = home().join("silero-v5.1.2.bin");
        // Pe internet nu e nevoie de model.
        let Some(quality) = quality else { return Ok(Tools { net: net.clone(), ffmpeg, model: PathBuf::new(), vad, player: Mutex::new(None) }) };
        let model = quality.model();
        let path = home().join(model.0.rsplit('/').next().unwrap());
        let size = if quality == Quality::Best { "570 MB" } else { "190 MB" };
        fetch(net, model, &path, &format!("Pregătesc: modelul de transcriere ({size}, o singură dată)"), cancel, report)?;
        fetch(net, VAD, &vad, "Pregătesc: detectorul de voce", cancel, report)?;
        Ok(Tools { net: net.clone(), ffmpeg, model: path, vad, player: Mutex::new(None) })
    }

    /// yt-dlp se schimbă des, așa că îl compar cu ultima versiune publicată; Deno îi trebuie doar pentru YouTube.
    fn player(&self, cancel: &AtomicBool, report: Report) -> Result<(PathBuf, Option<PathBuf>)> {
        let mut slot = self.player.lock().unwrap();
        if let Some(p) = &*slot { return Ok(p.clone()) }
        let name = if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp_linux" };
        let exe = home().join(name);
        let latest = self.net.get(&format!("{YTDLP}SHA2-256SUMS"), cancel).ok()
            .and_then(|p| p.html.lines().find_map(|l| l.split_once("  ").filter(|(_, n)| n.trim() == name).map(|(h, _)| h.to_string())));
        match latest {
            Some(sha) if sha256(&exe).as_deref() != Some(sha.as_str()) => {
                let what = "Pregătesc: descărcătorul pentru playere externe (24 MB)";
                self.net.verified(&format!("{YTDLP}{name}"), &sha, &exe, cancel, &|d, t| report(what, d as f32 / t.max(1) as f32))?;
                #[cfg(unix)]
                { use std::os::unix::fs::PermissionsExt; fs::set_permissions(&exe, fs::Permissions::from_mode(0o755))?; }
            }
            None if !exe.exists() => bail!("Nu am putut descărca yt-dlp, necesar pentru acest player"),
            _ => {}
        }
        let deno = if cfg!(windows) { fetch_exe(&self.net, DENO, "deno.exe", "Pregătesc: componenta pentru YouTube (45 MB, o singură dată)", cancel, report).ok() } else { None };
        Ok(slot.insert((exe, deno)).clone())
    }

    /// Salvează ca MP4 un video dintr-un player extern (YouTube, Vimeo, Bunny, HLS și altele).
    pub fn from_player(&self, url: &str, referer: &str, dest: &Path, cancel: &AtomicBool, report: Report) -> Result<()> {
        let (exe, deno) = self.player(cancel, report)?;
        let base = dest.with_extension("");
        let mut c = Command::new(exe);
        c.args(["--no-config", "--no-playlist", "--no-warnings", "--newline", "--no-part", "--retries", "10", "--fragment-retries", "10", "-N", "4",
            "-S", "vcodec:h264,res:1080,acodec:aac", "--merge-output-format", "mp4", "--remux-video", "mp4", "--progress-template", "download:P %(progress._percent_str)s"]);
        if self.ffmpeg.is_absolute() { c.arg("--ffmpeg-location").arg(&self.ffmpeg); }
        if let Some(d) = deno { c.arg("--js-runtimes").arg(format!("deno:{}", d.display())); }
        if !url.contains("youtube.com") { c.args(["--referer", referer]); }
        let mut name = base.as_os_str().to_string_lossy().replace('%', "%%");
        name.push_str(".%(ext)s");
        c.arg("-o").arg(name).arg("--").arg(url);
        let r = run(c, cancel, &mut |l| if let Some(p) = l.strip_prefix("P ").and_then(|p| p.trim().trim_end_matches('%').parse::<f32>().ok()) { report("", p / 100.0) });
        if let Err(e) = r { bail!("{}", player_error(&e.to_string())) }
        if !dest.exists() { bail!("Playerul nu a dat un fișier video") }
        Ok(())
    }
}

fn player_error(e: &str) -> String {
    let l = e.to_lowercase();
    if l.contains("drm") { "Video protejat DRM: nu se poate salva".into() }
    else if l.contains("sign in to confirm") || l.contains("not a bot") { "YouTube a cerut verificare. Încearcă din nou mai târziu".into() }
    else if l.contains("private video") || l.contains("sign in") || l.contains("login") { "Playerul cere un cont separat pentru acest video".into() }
    else if l.contains("unsupported url") { "Player necunoscut: am păstrat doar linkul".into() }
    else { format!("Playerul nu a permis salvarea ({})", e.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("").trim_start_matches("ERROR: ").chars().take(180).collect::<String>()) }
}

fn sha256(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    Some(Sha256::digest(fs::read(path).ok()?).iter().map(|b| format!("{b:02x}")).collect())
}

/// Fără fereastră neagră pe Windows.
pub fn quiet(c: &mut Command) -> &mut Command {
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; c.creation_flags(0x0800_0000); }
    c
}

pub fn kill(child: &mut Child) {
    #[cfg(windows)]
    { let _ = quiet(Command::new("taskkill").args(["/T", "/F", "/PID", &child.id().to_string()])).stdout(Stdio::null()).stderr(Stdio::null()).status(); }
    let _ = child.kill();
    let _ = child.wait();
}

/// Rulează un program, dă fiecare linie mai departe și îl oprește dacă omul apasă Oprește.
pub fn run(mut c: Command, cancel: &AtomicBool, line: &mut dyn FnMut(&str)) -> Result<String> {
    let name = Path::new(c.get_program()).file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let mut child = quiet(&mut c).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().with_context(|| format!("Nu pot porni {name}"))?;
    let (tx, rx) = channel();
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || for l in BufReader::new(out).split(b'\n').map_while(Result::ok) { if tx.send(String::from_utf8_lossy(&l).into_owned()).is_err() { break } });
    let mut err = child.stderr.take().unwrap();
    let log = Arc::new(Mutex::new(String::new()));
    let log2 = log.clone();
    let errors = std::thread::spawn(move || { let mut b = vec![]; let _ = err.read_to_end(&mut b); *log2.lock().unwrap() = String::from_utf8_lossy(&b).into_owned(); });
    loop {
        if let Err(e) = check(cancel) { kill(&mut child); return Err(e) }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(l) => line(l.trim_end()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait()?;
    let _ = errors.join();
    let log = std::mem::take(&mut *log.lock().unwrap());
    if status.success() { Ok(log) } else { bail!("{}", if log.trim().is_empty() { format!("{name} s-a oprit cu eroare") } else { log }) }
}

/// Codecul audio al fișierului sau `None` dacă nu are sunet.
pub fn audio_codec(ffmpeg: &Path, file: &Path, cancel: &AtomicBool) -> Result<Option<String>> {
    let mut c = Command::new(ffmpeg);
    c.args(["-hide_banner", "-nostdin", "-i"]).arg(file);
    let info = match run(c, cancel, &mut |_| {}) { Ok(s) => s, Err(e) => { check(cancel)?; e.to_string() } };
    if !info.contains("Stream #") { bail!("Fișierul video e deteriorat sau are un format necunoscut") }
    Ok(info.lines().find_map(|l| l.split_once("Audio: ")).map(|(_, r)| r.split([' ', ',']).next().unwrap_or("").to_string()))
}

/// Scoate sunetul într-un M4A mic; dacă e deja AAC, îl copiază fără pierderi.
pub fn extract_audio(ffmpeg: &Path, video: &Path, codec: &str, dest: &Path, cancel: &AtomicBool) -> Result<()> {
    let tmp = dest.with_extension("part.m4a");
    let mut c = Command::new(ffmpeg);
    c.args(["-hide_banner", "-nostdin", "-v", "error", "-y", "-i"]).arg(video).args(["-map", "0:a:0", "-vn"]);
    if codec == "aac" { c.args(["-c:a", "copy"]); } else { c.args(["-c:a", "aac", "-b:a", "96k"]); }
    c.args(["-movflags", "+faststart"]).arg(&tmp);
    if let Err(e) = run(c, cancel, &mut |_| {}) { let _ = fs::remove_file(&tmp); return Err(e.context("Nu am putut scoate sunetul")) }
    fs::rename(tmp, dest)?;
    Ok(())
}
