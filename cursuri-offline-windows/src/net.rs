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
