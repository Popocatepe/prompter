//! Cereri HTTP: o singură sesiune cu cookie-uri, reluări și descărcări care continuă de unde au rămas.
use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig};
use ureq::{Agent, ResponseExt};

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36";

#[derive(Clone)]
pub struct Net {
    agent: Agent,
}

pub struct Page {
    pub url: String,
    pub html: String,
}

fn transient(status: u16) -> bool {
    matches!(status, 408 | 425 | 429 | 500 | 502 | 503 | 504 | 508 | 520..=524)
}

pub fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { bail!("Oprit") }
    Ok(())
}

pub fn pause(cancel: &AtomicBool, ms: u64) -> Result<()> {
    for _ in 0..ms.div_ceil(100) {
        check(cancel)?;
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

impl Net {
    pub fn new() -> Net {
        let config = Agent::config_builder()
            .http_status_as_error(false)
            .user_agent(UA)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(90)))
            .max_idle_connections(32)
            .max_idle_connections_per_host(20)
            .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
            .build();
        Net { agent: config.into() }
    }

    fn page(mut r: ureq::http::Response<ureq::Body>) -> Result<Page> {
        let status = r.status().as_u16();
        let url = r.get_uri().to_string();
        if status >= 400 { bail!("Serverul a răspuns cu codul {status} la {url}") }
        let html = r.body_mut().with_config().limit(60 << 20).lossy_utf8(true).read_to_string()?;
        Ok(Page { url, html })
    }

    pub fn get(&self, url: &str, cancel: &AtomicBool) -> Result<Page> {
        let mut wait = 1500;
        for attempt in 1.. {
            check(cancel)?;
            let sent = self.agent.get(url).config().timeout_recv_body(Some(Duration::from_secs(120))).build().call();
            let again = match &sent {
                Ok(r) => transient(r.status().as_u16()),
                Err(_) => true,
            };
            if !again || attempt == 4 {
                return Self::page(sent.with_context(|| format!("Nu pot deschide {url}"))?);
            }
            pause(cancel, wait)?;
            wait *= 2;
        }
        unreachable!()
    }

    /// Cerere pentru API și playlisturi: întoarce (cod, adresa finală, text) și reîncearcă erorile trecătoare.
    pub fn request(&self, url: &str, headers: &[(&str, &str)], json: Option<&str>, cancel: &AtomicBool) -> Result<(u16, String, String)> {
        let limit = Some(Duration::from_secs(60));
        let mut wait = 1500;
        for attempt in 1.. {
            check(cancel)?;
            let sent = match json {
                Some(body) => {
                    let mut r = self.agent.post(url).header("Content-Type", "application/json");
                    for (k, v) in headers { r = r.header(*k, *v) }
                    r.config().timeout_recv_body(limit).build().send(body)
                }
                None => {
                    let mut r = self.agent.get(url);
                    for (k, v) in headers { r = r.header(*k, *v) }
                    r.config().timeout_recv_body(limit).build().call()
                }
            };
            let read = sent.and_then(|mut r| {
                let (status, at) = (r.status().as_u16(), r.get_uri().to_string());
                Ok((status, at, r.body_mut().with_config().limit(60 << 20).lossy_utf8(true).read_to_string()?))
            });
            match read {
                Ok(r) if !transient(r.0) || attempt == 4 => return Ok(r),
                Err(e) if attempt == 4 => return Err(e).context("Eroare de rețea"),
                _ => {}
            }
            pause(cancel, wait)?;
            wait *= 2;
        }
        unreachable!()
    }

    /// Trimite un fișier și așteaptă răspunsul. Lucrează pe alt fir, ca „Oprește” să nu aștepte după server.
    pub fn upload(&self, url: &str, auth: &str, kind: &'static str, body: Vec<u8>, cancel: &AtomicBool) -> Result<(u16, String)> {
        let body = std::sync::Arc::new(body);
        for attempt in 0.. {
            let (tx, rx) = std::sync::mpsc::channel();
            let (agent, url, auth, body) = (self.agent.clone(), url.to_string(), auth.to_string(), body.clone());
            std::thread::spawn(move || {
                let sent = agent.post(&url).header("Authorization", auth).header("Content-Type", kind)
                    .config().timeout_recv_response(Some(Duration::from_secs(660))).timeout_recv_body(Some(Duration::from_secs(120))).build().send(&body[..]);
                let _ = tx.send(sent.and_then(|mut r| Ok((r.status().as_u16(), r.body_mut().with_config().limit(60 << 20).lossy_utf8(true).read_to_string()?))));
            });
            let sent = loop {
                check(cancel)?;
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(r) => break r,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => bail!("Trimiterea s-a întrerupt"),
                }
            };
            match sent {
                Ok(r) if !transient(r.0) || attempt == 4 => return Ok(r),
                Err(e) if attempt == 4 => return Err(e).context("Eroare de rețea"),
                _ => pause(cancel, 2000 << attempt)?,
            }
        }
        unreachable!()
    }

    pub fn playlist(&self, url: &str, referer: &str, cancel: &AtomicBool) -> Result<(String, String)> {
        let (status, at, text) = self.request(url, &[("Referer", referer)], None, cancel)?;
        if status != 200 { return Err(Refused(status).into()) }
        Ok((at, text))
    }

    /// O bucată de video: fișierul apare la destinație doar când e complet. `range` înseamnă (început, lungime).
    pub fn segment(&self, url: &str, range: Option<(u64, u64)>, referer: &str, dest: &Path, cancel: &AtomicBool) -> Result<()> {
        let part = crate::names::with_suffix(dest, ".part");
        for attempt in 0.. {
            check(cancel)?;
            match self.segment_once(url, range, referer, &part, cancel) {
                Ok(()) => break,
                Err(e) => {
                    check(cancel)?;
                    if e.is::<Refused>() || attempt == 4 { return Err(e) }
                    pause(cancel, 1000 << attempt)?;
                }
            }
        }
        fs::rename(&part, dest).with_context(|| format!("Nu pot scrie {}", dest.display()))
    }

    fn segment_once(&self, url: &str, range: Option<(u64, u64)>, referer: &str, part: &Path, cancel: &AtomicBool) -> Result<()> {
        let mut req = self.agent.get(url).header("Accept-Encoding", "identity").header("Referer", referer);
        if let Some((from, len)) = range { req = req.header("Range", format!("bytes={from}-{}", from + len - 1)) }
        let mut r = req.config().timeout_recv_body(Some(Duration::from_secs(120))).build().call()?;
        let status = r.status().as_u16();
        if transient(status) { bail!("Serverul e ocupat (cod {status})") }
        if status != if range.is_some() { 206 } else { 200 } { return Err(Refused(status).into()) }
        let total = range.map(|r| r.1).or_else(|| r.headers().get("content-length")?.to_str().ok()?.parse().ok());
        let mut file = File::create(part).context("Nu pot scrie pe disc. Verifică spațiul liber")?;
        let mut body = r.body_mut().as_reader();
        let (mut buf, mut done) = (vec![0u8; 64 << 10], 0u64);
        loop {
            check(cancel)?;
            let n = body.read(&mut buf)?;
            if n == 0 { break }
            file.write_all(&buf[..n]).context("Nu pot scrie pe disc. Verifică spațiul liber")?;
            done += n as u64;
        }
        if total.is_some_and(|t| t != done) { bail!("Conexiunea s-a întrerupt") }
        Ok(())
    }

    /// Cookie-urile sesiunii deschise de om în browser, doar pentru domeniul lor.
    pub fn cookie(&self, domain: &str, name: &str, value: &str) {
        let host = domain.trim_start_matches('.');
        let Ok(uri) = format!("https://{host}/").parse::<ureq::http::Uri>() else { return };
        if let Ok(c) = ureq::Cookie::parse(format!("{name}={value}; Domain={host}; Path=/; Secure"), &uri) { let _ = self.agent.cookie_jar_lock().insert(c, &uri); }
    }

    pub fn post(&self, url: &str, form: &[(String, String)]) -> Result<Page> {
        let r = self.agent.post(url)
            .send_form(form.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .context("Nu mă pot conecta la platformă")?;
        Self::page(r)
    }

    pub fn bytes(&self, url: &str, max: u64) -> Result<(Vec<u8>, String)> {
        let mut r = self.agent.get(url).config().timeout_recv_body(Some(Duration::from_secs(120))).build().call()?;
        if r.status().as_u16() != 200 { bail!("cod {}", r.status().as_u16()) }
        let kind = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        Ok((r.body_mut().with_config().limit(max).read_to_vec()?, kind))
    }

    /// Primii octeți ai unui link și ce spune serverul despre el, fără să descarce tot.
    pub fn head(&self, url: &str, tries: u32, cancel: &AtomicBool) -> Result<Head> {
        let limit = Some(Duration::from_secs(30));
        for attempt in 1.. {
            check(cancel)?;
            let sent = self.agent.get(url).header("Accept-Encoding", "identity").header("Range", "bytes=0-8191")
                .config().timeout_connect(Some(Duration::from_secs(10))).timeout_recv_response(limit).timeout_recv_body(limit).build().call();
            let read = sent.map_err(anyhow::Error::from).and_then(|mut r| {
                let text = |n: &str| r.headers().get(n).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()).unwrap_or_default();
                let mut h = Head { status: r.status().as_u16(), url: r.get_uri().to_string(), kind: text("content-type").to_lowercase(), name: disposition(&text("content-disposition")), first: vec![] };
                r.body_mut().as_reader().take(8192).read_to_end(&mut h.first)?;
                Ok(h)
            });
            match read {
                Ok(h) if !transient(h.status) || attempt == tries => return Ok(h),
                Err(e) if attempt == tries => return Err(e.context("Eroare de rețea")),
                _ => pause(cancel, 1500 << attempt)?,
            }
        }
        unreachable!()
    }

    /// Descarcă în `<dest>.part` și redenumește la final. O întrerupere continuă de unde a rămas.
    pub fn download(&self, url: &str, referer: Option<&str>, dest: &Path, cancel: &AtomicBool, progress: &dyn Fn(u64, u64)) -> Result<()> {
        let part = crate::names::with_suffix(dest, ".part");
        if let Some(dir) = dest.parent() { fs::create_dir_all(dir)? }
        let mut resumable = true;
        let mut failures = 0;
        loop {
            check(cancel)?;
            let have = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            match self.piece(url, referer, &part, have, resumable, cancel, progress) {
                Ok(Piece::Done) => break,
                Ok(Piece::NoRange) => resumable = false,
                Err(e) => {
                    check(cancel)?;
                    let now = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
                    failures = if now > have && resumable { 0 } else { failures + 1 };
                    if e.is::<Refused>() || failures >= 5 { return Err(e) }
                    pause(cancel, 2000 * (failures + 1))?;
                }
            }
        }
        fs::rename(&part, dest).with_context(|| format!("Nu pot scrie {}", dest.display()))
    }

    #[allow(clippy::too_many_arguments)]
    fn piece(&self, url: &str, referer: Option<&str>, part: &Path, have: u64, resumable: bool, cancel: &AtomicBool, progress: &dyn Fn(u64, u64)) -> Result<Piece> {
        // O conexiune blocată se închide după 10 minute și se reia; fără reluare pe server, lăsăm timp pentru tot fișierul.
        let limit = Duration::from_secs(if resumable { 600 } else { 6 * 3600 });
        let mut req = self.agent.get(url).header("Accept-Encoding", "identity");
        if resumable { req = req.header("Range", format!("bytes={have}-")) }
        if let Some(r) = referer { req = req.header("Referer", r) }
        let mut r = req.config().timeout_recv_body(Some(limit)).build().call()?;
        let status = r.status().as_u16();
        let head = |n: &str| r.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
        let range_total = head("content-range").and_then(|v| v.rsplit('/').next()?.parse::<u64>().ok());
        let (start, total) = match status {
            416 if range_total == Some(have) && have > 0 => return Ok(Piece::Done),
            416 => { let _ = fs::remove_file(part); bail!("Fișierul s-a schimbat pe server, îl iau de la capăt") }
            206 => (have, range_total.unwrap_or(0)),
            200 if resumable && have > 0 => { let _ = fs::remove_file(part); return Ok(Piece::NoRange) }
            200 => (0, head("content-length").and_then(|v| v.parse().ok()).unwrap_or(0)),
            s if transient(s) => bail!("Serverul e ocupat (cod {s})"),
            s => return Err(Refused(s).into()),
        };
        if head("content-type").is_some_and(|t| t.starts_with("text/html")) { return Err(Refused(0).into()) }
        let mut file = if start > 0 { OpenOptions::new().append(true).open(part)? } else { File::create(part)? };
        let mut body = r.body_mut().as_reader();
        let mut buf = vec![0u8; 256 << 10];
        let mut done = start;
        loop {
            check(cancel)?;
            let n = body.read(&mut buf)?;
            if n == 0 { break }
            file.write_all(&buf[..n]).context("Nu pot scrie pe disc. Verifică spațiul liber")?;
            done += n as u64;
            progress(done, total);
        }
        file.flush()?;
        if total > 0 && done < total { bail!("Conexiunea s-a întrerupt") }
        Ok(Piece::Done)
    }

    /// Descarcă un fișier și îl păstrează doar dacă suma de control e cea așteptată.
    pub fn verified(&self, url: &str, sha256: &str, dest: &Path, cancel: &AtomicBool, progress: &dyn Fn(u64, u64)) -> Result<()> {
        let tmp = crate::names::with_suffix(dest, ".nou");
        self.download(url, None, &tmp, cancel, progress)?;
        let mut file = File::open(&tmp)?;
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 { break }
            hash.update(&buf[..n]);
        }
        drop(file);
        let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if !got.eq_ignore_ascii_case(sha256) {
            let _ = fs::remove_file(&tmp);
            return Err(anyhow!("Fișierul descărcat de la {url} nu corespunde sumei de control. L-am șters"));
        }
        fs::rename(&tmp, dest)?;
        Ok(())
    }
}

pub struct Head { pub status: u16, pub url: String, pub kind: String, pub name: String, pub first: Vec<u8> }

/// Numele din `Content-Disposition`; varianta `filename*` păstrează diacriticele.
fn disposition(v: &str) -> String {
    if let Some(i) = v.find("filename*=") {
        let raw = v[i + 10..].split(';').next().unwrap_or("").trim().trim_matches('"');
        let raw = raw.splitn(3, '\'').nth(2).unwrap_or(raw);
        if let Some(n) = url::form_urlencoded::parse(format!("x={}", raw.replace('+', "%2B").replace('&', "%26")).as_bytes()).next() { return n.1.into_owned() }
    }
    let Some(i) = v.find("filename=") else { return String::new() };
    let raw = v[i + 9..].trim();
    match raw.strip_prefix('"') { Some(q) => q.split('"').next().unwrap_or(""), None => raw.split(';').next().unwrap_or("") }.trim().to_string()
}

enum Piece { Done, NoRange }

#[derive(Debug)]
struct Refused(u16);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            0 => write!(f, "Serverul a trimis o pagină în loc de fișier"),
            404 | 410 => write!(f, "Fișierul nu mai există pe server"),
            401 | 403 => write!(f, "Serverul nu dă acces la fișier (cod {})", self.0),
            s => write!(f, "Serverul a răspuns cu codul {s}"),
        }
    }
}
impl std::error::Error for Refused {}

/// Linkul semnat nu mai e valabil și trebuie cerut din nou.
/// Serverul a trimis o pagină web în locul fișierului.
pub fn not_a_file(e: &anyhow::Error) -> bool { matches!(e.downcast_ref::<Refused>(), Some(Refused(0))) }

pub fn expired(e: &anyhow::Error) -> bool { matches!(e.downcast_ref::<Refused>(), Some(Refused(401 | 403 | 410))) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_from_the_server() {
        assert_eq!(disposition("attachment; filename=\"BabyAlbum.pptx\"; filename*=UTF-8''Baby%20album%20%C8%99i.pptx"), "Baby album și.pptx");
        assert_eq!(disposition("attachment; filename=\"6.1 Condiții; 2026.pdf\""), "6.1 Condiții; 2026.pdf");
        assert_eq!(disposition("inline; filename=a.pdf; size=1"), "a.pdf");
        assert_eq!(disposition("inline"), "");
    }
}
