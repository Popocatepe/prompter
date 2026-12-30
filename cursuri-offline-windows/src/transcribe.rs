//! Transcriere locală cu whisper.cpp. Rulează într-un proces separat: dacă driverul plăcii video
//! îl oprește, aplicația îl repornește pe procesor și continuă.
use crate::net::check;
use crate::tools::{Tools, kill, quiet};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;
use whisper_rs_sys as w;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Segment { pub t0: f32, pub t1: f32, pub text: String }

// ---------- partea care rulează în procesul separat ----------

#[derive(Serialize, Deserialize)]
struct Setup { model: PathBuf, vad: PathBuf, ffmpeg: PathBuf, language: String, gpu: bool }

fn say(kind: char, body: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{kind} {body}");
    let _ = out.flush();
}

unsafe extern "C" fn silent(_: w::ggml_log_level, _: *const c_char, _: *mut c_void) {}
unsafe extern "C" fn on_progress(_: *mut w::whisper_context, _: *mut w::whisper_state, p: c_int, _: *mut c_void) { say('P', &p.to_string()) }

/// Prima placă video dedicată, altfel cea integrată: (indexul pentru whisper, nume).
#[cfg(windows)]
fn pick_gpu() -> Option<(i32, String)> {
    let mut found: Vec<(bool, String)> = vec![];
    unsafe {
        for i in 0..w::ggml_backend_dev_count() {
            let d = w::ggml_backend_dev_get(i);
            let t = w::ggml_backend_dev_type(d);
            let gpu = t == w::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU;
            if gpu || t == w::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_IGPU {
                found.push((gpu, CStr::from_ptr(w::ggml_backend_dev_description(d)).to_string_lossy().into_owned()));
            }
        }
    }
    // Plăcile „software” (WARP, llvmpipe) sunt mai lente decât procesorul.
    // CURSURI_ORICE_GPU le acceptă, pentru teste.
    let any = std::env::var_os("CURSURI_ORICE_GPU").is_some();
    let real = |n: &str| any || !["llvmpipe", "SwiftShader", "Microsoft Basic"].iter().any(|s| n.contains(s));
    let i = found.iter().position(|(d, n)| *d && real(n)).or_else(|| found.iter().position(|(_, n)| real(n)))?;
    Some((i as i32, found[i].1.clone()))
}
#[cfg(not(windows))]
fn pick_gpu() -> Option<(i32, String)> { None }

fn threads() -> i32 {
    let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) as i32;
    if n <= 4 { n } else { (n / 2).clamp(4, 12) }
}

fn decode(ffmpeg: &Path, file: &Path) -> Result<Vec<f32>> {
    let mut child = quiet(Command::new(ffmpeg).args(["-nostdin", "-v", "error", "-i"]).arg(file).args(["-map", "0:a:0", "-vn", "-ac", "1", "-ar", "16000", "-f", "s16le", "-"]))
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().context("Nu pot porni ffmpeg")?;
    let mut raw = vec![];
    child.stdout.take().unwrap().read_to_end(&mut raw)?;
    let ok = child.wait()?.success();
    if raw.is_empty() || !ok { bail!("Nu am putut citi sunetul") }
    Ok(raw.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b) as f32 / 32768.0).collect())
}

fn transcribe(ctx: *mut w::whisper_context, s: &Setup, file: &Path) -> Result<Vec<Segment>> {
    let pcm = decode(&s.ffmpeg, file)?;
    if pcm.len() < 1600 { return Ok(vec![]) }
    let language = CString::new(s.language.as_str())?;
    let vad = CString::new(s.vad.to_string_lossy().as_bytes())?;
    unsafe {
        let mut p = w::whisper_full_default_params(w::whisper_sampling_strategy_WHISPER_SAMPLING_GREEDY);
        p.n_threads = threads();
        p.language = language.as_ptr();
        p.no_context = true;
        p.print_progress = false;
        p.print_realtime = false;
        p.print_special = false;
        p.print_timestamps = false;
        p.suppress_nst = true;
        p.progress_callback = Some(on_progress);
        p.vad = true;
        p.vad_model_path = vad.as_ptr();
        p.vad_params.min_silence_duration_ms = 500;
        p.vad_params.speech_pad_ms = 200;
        if w::whisper_full(ctx, p, pcm.as_ptr(), pcm.len() as c_int) != 0 { bail!("Transcrierea a eșuat") }
        Ok((0..w::whisper_full_n_segments(ctx)).filter_map(|i| {
            let text = CStr::from_ptr(w::whisper_full_get_segment_text(ctx, i)).to_string_lossy().trim().to_string();
            (!text.is_empty()).then(|| Segment { t0: w::whisper_full_get_segment_t0(ctx, i) as f32 / 100.0, t1: w::whisper_full_get_segment_t1(ctx, i) as f32 / 100.0, text })
        }).collect())
    }
}

pub fn worker(setup: &str) -> Result<()> {
    let s: Setup = serde_json::from_str(setup)?;
    #[cfg(all(windows, target_arch = "x86_64"))]
    if !(std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")) { bail!("Procesorul acestui PC e prea vechi pentru transcriere (îi lipsește AVX2)") }
    let (ctx, gpu) = unsafe {
        w::whisper_log_set(Some(silent), std::ptr::null_mut());
        w::ggml_log_set(Some(silent), std::ptr::null_mut());
        let gpu = if s.gpu { pick_gpu() } else { None };
        let mut p = w::whisper_context_default_params();
        p.use_gpu = gpu.is_some();
        p.flash_attn = true;
        p.gpu_device = gpu.as_ref().map_or(0, |g| g.0);
        let model = CString::new(s.model.to_string_lossy().as_bytes())?;
        (w::whisper_init_from_file_with_params(model.as_ptr(), p), gpu)
    };
    if ctx.is_null() { bail!("Modelul de transcriere nu s-a încărcat") }
    say('R', &gpu.as_ref().map_or("procesor".into(), |g| format!("placa video {}", g.1)));
    for line in std::io::stdin().lock().lines() {
        match transcribe(ctx, &s, Path::new(&serde_json::from_str::<String>(&line?)?)) {
            Ok(segments) => say('S', &serde_json::to_string(&segments)?),
            Err(e) => say('E', &e.to_string()),
        }
    }
    unsafe { w::whisper_free(ctx) }
    Ok(())
}

// ---------- partea din aplicație ----------

struct Worker { child: Child, input: ChildStdin, lines: Receiver<String> }
impl Drop for Worker { fn drop(&mut self) { kill(&mut self.child) } }

pub struct Transcriber { setup: Setup, worker: Option<Worker>, pub engine: String }

enum Failure { Died, Other(anyhow::Error) }

impl Transcriber {
    pub fn new(tools: &Tools, language: &str) -> Transcriber {
        let gpu = std::env::var_os("CURSURI_FARA_GPU").is_none();
        // whisper.cpp nu citește căi cu diacritice pe Windows: procesul pornește din folderul modelelor și primește doar numele.
        let name = |p: &Path| PathBuf::from(p.file_name().unwrap_or_default());
        Transcriber { setup: Setup { model: name(&tools.model), vad: name(&tools.vad), ffmpeg: tools.ffmpeg.clone(), language: language.into(), gpu }, worker: None, engine: String::new() }
    }

    fn start(&mut self, cancel: &AtomicBool) -> Result<(), Failure> {
        let run = || -> Result<Worker> {
            let mut c = Command::new(std::env::current_exe()?);
            c.arg("--worker").arg(serde_json::to_string(&self.setup)?).current_dir(crate::tools::home());
            let mut child = quiet(&mut c).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
            let (tx, lines) = channel();
            let out = BufReader::new(child.stdout.take().unwrap());
            std::thread::spawn(move || for l in out.lines().map_while(Result::ok) { if tx.send(l).is_err() { break } });
            Ok(Worker { input: child.stdin.take().unwrap(), child, lines })
        };
        let worker = run().map_err(|e| Failure::Other(e.context("Nu pot porni transcrierea")))?;
        let ready = answer(&worker, cancel, &mut |_| {})?;
        if let Some(e) = ready.strip_prefix("E ") { return Err(Failure::Other(anyhow!("{e}"))) }
        self.engine = ready.strip_prefix("R ").unwrap_or("procesor").to_string();
        self.worker = Some(worker);
        Ok(())
    }

    fn attempt(&mut self, audio: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(f32)) -> Result<Vec<Segment>, Failure> {
        if self.worker.is_none() { self.start(cancel)? }
        let worker = self.worker.as_mut().unwrap();
        let job = serde_json::to_string(&audio.to_string_lossy()).map_err(|e| Failure::Other(e.into()))?;
        if writeln!(worker.input, "{job}").and_then(|_| worker.input.flush()).is_err() { return Err(Failure::Died) }
        let reply = answer(worker, cancel, progress)?;
        if let Some(json) = reply.strip_prefix("S ") { serde_json::from_str(json).map_err(|e| Failure::Other(e.into())) }
        else { Err(Failure::Other(anyhow!("{}", reply.strip_prefix("E ").unwrap_or("Transcrierea a eșuat")))) }
    }

    pub fn run(&mut self, audio: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(f32)) -> Result<Vec<Segment>> {
        loop {
            match self.attempt(audio, cancel, progress) {
                Ok(s) => return Ok(s),
                Err(Failure::Died) => {
                    self.worker = None;
                    check(cancel)?;
                    if !self.setup.gpu { bail!("Transcrierea s-a oprit. Poate nu ajunge memoria: încearcă varianta Rapid") }
                    self.setup.gpu = false;
                }
                Err(Failure::Other(e)) => {
                    if check(cancel).is_err() { self.worker = None }
                    return Err(e);
                }
            }
        }
    }
}

fn answer(worker: &Worker, cancel: &AtomicBool, progress: &mut dyn FnMut(f32)) -> Result<String, Failure> {
    loop {
        check(cancel).map_err(Failure::Other)?;
        match worker.lines.recv_timeout(Duration::from_millis(200)) {
            Ok(l) => match l.strip_prefix("P ") { Some(p) => progress(p.parse().unwrap_or(0.0) / 100.0), None => return Ok(l) },
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(Failure::Died),
        }
    }
}
