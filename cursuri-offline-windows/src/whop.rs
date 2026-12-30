//! Cursurile Whop prin API-ul oficial, doar citire: https://docs.whop.com/api-reference
//! Autentificarea are loc în browserul omului; aplicația nu vede parola.
use crate::job::{Names, Source};
use crate::names;
use crate::net::{Net, check};
use crate::site::{Content, Course, Item, Kind, Media, Module, Outline, escape};
use crate::{system, tools};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;
use url::form_urlencoded::{Serializer, byte_serialize};

pub const REDIRECT: &str = "http://localhost:3000/callback";
pub const HOME: &str = "https://whop.com/";
pub const DEVELOPER: &str = "https://whop.com/dashboard/developer";
const SCOPE: &str = "openid courses:read";
const AGENT: &str = concat!("CursuriOffline/", env!("CARGO_PKG_VERSION"));
const SIGN_IN: &str = "Conexiunea cu Whop a expirat. Conectează-te din nou";

#[derive(Serialize, Deserialize, Clone)]
struct Tokens { access: String, refresh: Option<String>, expires: u64 }

pub struct Whop {
    net: Net,
    client: String,
    api: String,
    oauth: String,
    mux: String,
    tokens: Mutex<Option<Tokens>>,
    /// Când a început omul cursul: unele lecții se deschid la un număr de zile de atunci.
    started: Mutex<HashMap<String, Option<String>>>,
}

/// Serverul local din teste, în locul Whop. Alte adrese sunt ignorate.
pub fn test_server() -> Option<String> { std::env::var("CURSURI_WHOP_TEST").ok().filter(|u| u.starts_with("http://127.0.0.1:")) }
fn vault() -> PathBuf { tools::home().join("whop.bin") }
pub fn connected() -> bool { vault().exists() }
fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() }
fn random(n: usize) -> Result<String> { let mut b = vec![0u8; n]; getrandom::fill(&mut b).map_err(|e| anyhow!("{e}"))?; Ok(B64.encode(b)) }
fn encode(s: &str) -> String { byte_serialize(s.as_bytes()).collect() }
fn text(v: &Value, k: &str) -> Option<String> { v[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string) }
fn list(v: &Value) -> Vec<&Value> { let mut l: Vec<_> = v.as_array().map(|a| a.iter().collect()).unwrap_or_default(); l.sort_by_key(|x| x["order"].as_i64().unwrap_or(0)); l }

pub fn valid_client(id: &str) -> bool { id.strip_prefix("app_").is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric())) }

/// Cursul sau secțiunea dintr-un link Whop: `cors_…` ori `exp_…`.
pub fn reference(link: &str) -> Option<String> {
    static COURSE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bcors_[A-Za-z0-9]+").unwrap());
    static EXPERIENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bexp_[A-Za-z0-9]+").unwrap());
    static SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/[^/]*-([A-Za-z0-9]{12,16})/app(?:/|$)").unwrap());
    let link = link.trim().split(['?', '#']).next().unwrap_or("");
    if link.contains("://") && !Url::parse(link).ok()?.host_str().is_some_and(|h| h == "whop.com" || h.ends_with(".whop.com")) { return None }
    COURSE.find(link).or_else(|| EXPERIENCE.find(link)).map(|m| m.as_str().to_string()).or_else(|| SLUG.captures(link).map(|c| format!("exp_{}", &c[1])))
}

impl Whop {
    pub fn new(client: &str) -> Whop {
        let test = test_server();
        let at = |real: &str, path: &str| test.as_ref().map_or(real.to_string(), |t| format!("{t}{path}"));
        let tokens = std::fs::read(vault()).ok().and_then(|b| serde_json::from_slice(&system::unprotect(&b).ok()?).ok());
        Whop {
            net: Net::new(), client: client.trim().into(), api: at("https://api.whop.com/api/v1", "/api/v1"), oauth: at("https://api.whop.com/oauth", "/oauth"),
            mux: at("https://stream.mux.com", "/mux"), tokens: Mutex::new(tokens), started: Mutex::default(),
        }
    }

    fn store(&self, slot: &mut Option<Tokens>, new: Option<Tokens>) -> Result<()> {
        match &new {
            Some(t) => { std::fs::create_dir_all(tools::home())?; std::fs::write(vault(), system::protect(&serde_json::to_vec(t)?)?).context("Nu pot salva conexiunea cu Whop")? }
            None => { let _ = std::fs::remove_file(vault()); }
        }
        *slot = new;
        Ok(())
    }

    /// OAuth 2.1 cu PKCE, client public: https://docs.whop.com/developer/guides/oauth
    pub fn connect(&self, cancel: &AtomicBool, open: &dyn Fn(&str)) -> Result<()> {
        if !valid_client(&self.client) { bail!("ID-ul începe cu app_ și conține doar litere și cifre") }
        // Browserul poate înțelege „localhost” ca IPv4 sau IPv6.
        let tried: Vec<_> = ["127.0.0.1:3000", "[::1]:3000"].iter().map(TcpListener::bind).collect();
        let busy = tried.iter().any(|d| d.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse));
        let doors: Vec<TcpListener> = tried.into_iter().flatten().collect();
        if busy || doors.is_empty() { bail!("Portul 3000 e folosit de alt program. Închide-l și încearcă din nou") }
        for d in &doors { d.set_nonblocking(true)? }
        let (verifier, state) = (random(48)?, random(24)?);
        let query = Serializer::new(String::new()).extend_pairs([("response_type", "code"), ("client_id", &self.client), ("redirect_uri", REDIRECT), ("scope", SCOPE), ("state", &state), ("nonce", &random(24)?),
            ("code_challenge", &B64.encode(Sha256::digest(&verifier))), ("code_challenge_method", "S256")]).finish();
        open(&format!("{}/authorize?{query}", self.oauth));
        let code = wait_for_code(&doors, &state, cancel)?;
        let t = self.token(json!({"grant_type": "authorization_code", "code": code, "redirect_uri": REDIRECT, "code_verifier": verifier}), cancel)
            .context("Whop a refuzat conectarea. Verifică ID-ul, adresa de revenire și permisiunea courses:read")?;
        self.store(&mut self.tokens.lock().unwrap(), Some(t))
    }

    pub fn disconnect(&self) {
        let mut slot = self.tokens.lock().unwrap();
        if let Some(r) = slot.as_ref().and_then(|t| t.refresh.clone()) {
            let _ = self.net.request(&format!("{}/revoke", self.oauth), &[], Some(&json!({"token": r, "client_id": self.client}).to_string()), &AtomicBool::new(false));
        }
        let _ = self.store(&mut slot, None);
    }

    fn token(&self, mut body: Value, cancel: &AtomicBool) -> Result<Tokens> {
        body["client_id"] = self.client.as_str().into();
        let (status, _, answer) = self.net.request(&format!("{}/token", self.oauth), &[("Accept", "application/json"), ("User-Agent", AGENT)], Some(&body.to_string()), cancel)?;
        if status != 200 { return Err(Denied(status).into()) }
        let v: Value = serde_json::from_str(&answer).context("Răspuns Whop neașteptat")?;
        Ok(Tokens { access: text(&v, "access_token").ok_or_else(|| anyhow!("Răspuns Whop neașteptat"))?, refresh: text(&v, "refresh_token"), expires: now() + v["expires_in"].as_u64().unwrap_or(3600) })
    }

    /// Jetonul de acces; `old` e unul pe care Whop tocmai l-a refuzat. Cel de reînnoire e valabil o singură dată, deci se salvează imediat.
    fn access(&self, old: Option<&str>, cancel: &AtomicBool) -> Result<String> {
        let mut slot = self.tokens.lock().unwrap();
        let t = slot.clone().ok_or_else(|| anyhow!(SIGN_IN))?;
        if old.map_or(now() + 60 < t.expires, |o| o != t.access) { return Ok(t.access) }
        let Some(r) = &t.refresh else { self.store(&mut slot, None)?; bail!(SIGN_IN) };
        match self.token(json!({"grant_type": "refresh_token", "refresh_token": r}), cancel) {
            Ok(new) => { let a = new.access.clone(); self.store(&mut slot, Some(new))?; Ok(a) }
            Err(e) if e.is::<Denied>() => { self.store(&mut slot, None)?; bail!(SIGN_IN) }
            Err(e) => Err(e),
        }
    }

    fn get(&self, path: &str, cancel: &AtomicBool) -> Result<Value> {
        let mut access = self.access(None, cancel)?;
        for again in [true, false] {
            let bearer = format!("Bearer {access}");
            let (status, _, body) = self.net.request(&format!("{}{path}", self.api), &[("Accept", "application/json"), ("User-Agent", AGENT), ("Authorization", &bearer), ("Api-Version-Date", "2026-12-23")], None, cancel)?;
            match status {
                200..=299 => return serde_json::from_str(&body).context("Răspuns Whop neașteptat"),
                401 if again => access = self.access(Some(&access), cancel)?,
                401 => bail!(SIGN_IN),
                s => return Err(Denied(s).into()),
            }
        }
        unreachable!()
    }

    /// Cursurile din spatele unui link copiat din browser.
    pub fn courses(&self, link: &str, cancel: &AtomicBool) -> Result<Vec<Course>> {
        let id = reference(link).ok_or_else(|| anyhow!("Linkul nu e al unui curs Whop. Deschide cursul în browser și copiază adresa de sus"))?;
        let denied = |e: anyhow::Error| if matches!(e.downcast_ref(), Some(Denied(403 | 404))) { anyhow!("Whop nu lasă aplicația să citească acest curs. Folosește varianta de mai jos, „Lecție cu lecție”") } else { e };
        if id.starts_with("cors_") {
            let v = self.get(&format!("/courses/{id}"), cancel).map_err(denied)?;
            return Ok(vec![Course { title: text(&v, "title").unwrap_or("Curs".into()), url: id }]);
        }
        let (mut out, mut after) = (vec![], String::new());
        loop {
            let v = self.get(&format!("/courses?first=50&experience_id={}{after}", encode(&id)), cancel).map_err(denied)?;
            out.extend(v["data"].as_array().into_iter().flatten().filter_map(|c| { let id = text(c, "id")?; Some(Course { title: text(c, "title").unwrap_or(id.clone()), url: id }) }));
            match text(&v["page_info"], "end_cursor").filter(|_| v["page_info"]["has_next_page"] == true) { Some(c) => after = format!("&after={}", encode(&c)), None => break }
        }
        if out.is_empty() { bail!("Pagina din link nu conține niciun curs vizibil pentru contul tău") }
        Ok(out)
    }

    fn content(&self, v: &Value) -> Content {
        let file = |f: &Value| Some((text(f, "filename").unwrap_or_default(), text(f, "url")?));
        let mut c = markdown(&text(v, "content").unwrap_or_default());
        let mut files: Vec<_> = file(&v["main_pdf"]).into_iter().chain(v["attachments"].as_array().into_iter().flatten().filter_map(file)).collect();
        for f in c.files.drain(..) { if !files.iter().any(|x| x.1 == f.1) { files.push(f) } }
        c.files = files;
        let asset = &v["video_asset"];
        match (text(asset, "signed_playback_id"), text(asset, "signed_video_playback_token"), text(asset, "playback_id")) {
            (Some(id), Some(t), _) => c.media.push(Media::Stream(format!("{}/{id}.m3u8?token={}", self.mux, encode(&t)), HOME.into())),
            (_, _, Some(id)) => c.media.push(Media::Stream(format!("{}/{id}.m3u8", self.mux), HOME.into())),
            _ if asset.is_object() => c.missing.push("Whop nu a dat linkul video-ului".into()),
            _ => {}
        }
        if let Some(id) = text(v, "embed_id") {
            match v["embed_type"].as_str() {
                Some("youtube") => c.media.push(Media::Player(format!("https://www.youtube.com/watch?v={id}"))),
                Some("loom") => c.media.push(Media::Player(format!("https://www.loom.com/share/{id}"))),
                _ => {}
            }
        }
        let questions = list(&v["assessment_questions"]);
        if !questions.is_empty() {
            c.body.push_str("<h2>Întrebări</h2><ol>");
            for q in questions {
                c.body.push_str(&format!("<li>{}<ul>", escape(q["question_text"].as_str().unwrap_or(""))));
                for o in list(&q["options"]) { if let Some(t) = text(o, "option_text") { c.body.push_str(&format!("<li>{}</li>", escape(&t))) } }
                c.body.push_str("</ul></li>");
            }
            c.body.push_str("</ol>");
        }
        c
    }
}

impl Source for Whop {
    fn net(&self) -> &Net { &self.net }
    fn names(&self) -> Names { Names::Whop }

    fn outline(&self, course: &Course, cancel: &AtomicBool) -> Result<Outline> {
        let v = self.get(&format!("/courses/{}", course.url), cancel)?;
        let mut modules: Vec<Module> = list(&v["chapters"]).into_iter().map(|c| Module {
            title: text(c, "title").unwrap_or_default(), summary: String::new(),
            items: list(&c["lessons"]).into_iter().filter_map(|l| Some(Item { title: text(l, "title").unwrap_or_default(), url: text(l, "id")?, kind: Kind::Lesson })).collect(),
        }).collect();
        // Creatorul cere parcurgerea în ordine: doar până la prima lecție neterminată.
        let all: Vec<String> = modules.iter().flat_map(|m| m.items.iter().map(|i| i.url.clone())).collect();
        if v["require_completing_lessons_in_order"] == true && v["completed_lessons_count"].as_u64().unwrap_or(0) < all.len() as u64 {
            let resume = text(&v["resume_lesson"], "id");
            let open = &all[..=resume.and_then(|r| all.iter().position(|i| *i == r)).unwrap_or(0)];
            for i in modules.iter_mut().flat_map(|m| &mut m.items) { if !open.contains(&i.url) { i.url.clear() } }
        }
        let started = text(&v, "started_at");
        self.started.lock().unwrap().extend(all.into_iter().map(|i| (i, started.clone())));
        Ok(Outline { modules, extra: vec![] })
    }

    fn lesson(&self, item: &Item, cancel: &AtomicBool) -> Result<Option<Content>> {
        let v = self.get(&format!("/course_lessons/{}", encode(&item.url)), cancel)
            .map_err(|e| if matches!(e.downcast_ref(), Some(Denied(403 | 404))) { anyhow!("Contul tău nu are acces la această lecție") } else { e })?;
        if let Some(days) = v["days_from_course_start_until_unlock"].as_i64().filter(|d| *d > 0) {
            let start = self.started.lock().unwrap().get(&item.url).cloned().flatten();
            let Some(start) = start.as_deref().and_then(seconds) else { bail!("Lecția se deschide la câteva zile după ce începi cursul în Whop") };
            let opens = start + days * 86400;
            if opens > now() as i64 { bail!("Creatorul deschide lecția pe {}. Pornește din nou descărcarea după această dată", date(opens)) }
        }
        Ok(Some(self.content(&v)))
    }
}

#[derive(Debug)]
struct Denied(u16);
impl std::fmt::Display for Denied { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "Whop a răspuns cu codul {}", self.0) } }
impl std::error::Error for Denied {}

fn wait_for_code(doors: &[TcpListener], state: &str, cancel: &AtomicBool) -> Result<String> {
    let end = Instant::now() + Duration::from_secs(600);
    while Instant::now() < end {
        check(cancel)?;
        for d in doors {
            let Ok((mut s, _)) = d.accept() else { continue };
            s.set_nonblocking(false)?;
            s.set_read_timeout(Some(Duration::from_secs(3)))?;
            let (mut buf, mut n) = ([0u8; 8192], 0);
            while n < buf.len() && !buf[..n].windows(2).any(|w| w == b"\r\n") { match s.read(&mut buf[n..]) { Ok(k) if k > 0 => n += k, _ => break } }
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            let answer = request.split(' ').nth(1).and_then(|p| Url::parse(REDIRECT).ok()?.join(p).ok()).filter(|u| u.path() == "/callback");
            let q: HashMap<String, String> = answer.map(|u| u.query_pairs().into_owned().collect()).unwrap_or_default();
            // Alte cereri (pictograma paginii, alte programe) nu opresc așteptarea.
            let ours = q.get("state").is_some_and(|s| s == state);
            let ok = ours && q.contains_key("code");
            let say = if ok { "Gata. Întoarce-te în aplicația Cursuri Offline; poți închide pagina." } else { "Conectarea nu a reușit. Încearcă din nou din aplicația Cursuri Offline." };
            let page = format!("<!doctype html><html lang=\"ro\"><meta charset=\"utf-8\"><title>Cursuri Offline</title><body style=\"font:20px 'Segoe UI',sans-serif;margin:3rem\">{say}");
            let _ = write!(s, "HTTP/1.1 {}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", if ours { "200 OK" } else { "404 Not Found" }, page.len());
            if ok { return Ok(q["code"].clone()) }
            if ours { bail!("Whop nu a permis conectarea: {}", q.get("error_description").or(q.get("error")).map_or("fără explicație", String::as_str)) }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("Nu am primit răspunsul de la Whop în 10 minute. Încearcă din nou")
}

/// Textul lecției ca HTML sigur: marcajele HTML scrise de creator devin text.
pub fn markdown(source: &str) -> Content {
    static DOCUMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(pdf|docx?|xlsx?|pptx?|csv|txt|rtf|epub|zip|rar|7z|mp3|m4a|wav|psd|ai|fig|json)$").unwrap());
    let mut c = Content::default();
    let mut link: Option<(String, String)> = None;
    let mut dropped = 0;
    let web = |u: &str| Url::parse(u).is_ok_and(|u| matches!(u.scheme(), "https" | "http"));
    let mut events = vec![];
    for e in Parser::new_ext(source, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS) {
        match e {
            Event::Html(t) | Event::InlineHtml(t) => events.push(Event::Text(t)),
            Event::SoftBreak => events.push(Event::HardBreak),
            Event::Start(Tag::Link { ref dest_url, .. }) => {
                if !web(dest_url) && !dest_url.starts_with("mailto:") { dropped += 1; continue }
                link = Some((dest_url.to_string(), String::new()));
                events.push(e);
            }
            Event::End(TagEnd::Link) if dropped > 0 => dropped -= 1,
            Event::End(TagEnd::Link) => {
                if let Some((u, t)) = link.take().filter(|l| web(&l.0)) {
                    if u.starts_with("https:") && DOCUMENT.is_match(u.split(['?', '#']).next().unwrap_or("")) { if !c.files.iter().any(|f| f.1 == u) { c.files.push((String::new(), u)) } }
                    else if !c.links.iter().any(|l| l.1 == u) { c.links.push((if t == u { String::new() } else { t }, u)) }
                }
                events.push(e);
            }
            Event::Start(Tag::Image { link_type, dest_url, title, id }) => events.push(Event::Start(Tag::Image { link_type, dest_url: if dest_url.starts_with("https:") { dest_url } else { "".into() }, title, id })),
            Event::Text(ref t) | Event::Code(ref t) => { if let Some(l) = &mut link { l.1.push_str(t) } events.push(e) }
            e => events.push(e),
        }
    }
    html::push_html(&mut c.body, events.into_iter());
    c.body = c.body.trim().to_string();
    c
}

/// Secunde din 1970 pentru o dată RFC 3339.
fn seconds(s: &str) -> Option<i64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let zone = s.get(19..).and_then(|z| { let i = z.rfind(['+', '-'])?; let (h, m) = z[i + 1..].split_once(':')?; Some((h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60) * if z.as_bytes()[i] == b'-' { -1 } else { 1 }) }).unwrap_or(0);
    Some((era * 146097 + doe - 719468) * 86400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)? - zone)
}

fn date(t: i64) -> String {
    let z = t.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:02}.{m:02}.{}", doy - (153 * mp + 2) / 5 + 1, yoe + era * 400 + i64::from(m <= 2))
}

/// Numele atașamentelor, la fel ca pe Android: `01 - Lecție - fișă.pdf`.
pub fn file_name(stem: &str, title: &str, url: &str) -> (String, String) {
    let (from_link, link_ext) = names::from_url(url);
    let (base, ext) = match title.rsplit_once('.') {
        Some((b, e)) if (1..=8).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric()) => (b.to_string(), e.to_ascii_lowercase()),
        _ => (if title.is_empty() { from_link } else { title.to_string() }, link_ext),
    };
    (format!("{stem} - {}", names::whop(&base, "fisier", 60)), ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_from_whop() {
        assert_eq!(reference("https://whop.com/joined/x/exp_Ab12/app/courses/cors_9Zz/lessons/lesn_1?a=1").as_deref(), Some("cors_9Zz"));
        assert_eq!(reference("https://whop.com/joined/x/curs-AbCdEf123456Gh/app/").as_deref(), Some("exp_AbCdEf123456Gh"));
        assert_eq!(reference(" cors_9Zz ").as_deref(), Some("cors_9Zz"));
        assert_eq!(reference("https://whop.com.rau.ro/cors_9Zz"), None);
        assert_eq!(reference("https://whop.com/discover"), None);
        assert!(valid_client("app_Ab1") && !valid_client("app_") && !valid_client("app_a&b") && !valid_client("biz_1"));
    }

    #[test]
    fn text_is_safe_and_links_are_found() {
        let c = markdown("# Titlu\nunu\ndoi <script>x()</script> [rău](javascript:x) [ghid](https://a.ro/g) [fișă](https://a.ro/F.PDF?x=1)\n\n<img src=x onerror=y>\n\n![p](https://a.ro/p.png)\n\n|a|b|\n|-|-|\n|1|2|");
        assert!(!c.body.contains("<script") && !c.body.contains("<img src=x") && !c.body.contains("javascript:"), "{}", c.body);
        assert!(c.body.contains("unu<br />") && c.body.contains("<table>") && c.body.contains("<img src=\"https://a.ro/p.png\""), "{}", c.body);
        assert_eq!(c.links, vec![("ghid".to_string(), "https://a.ro/g".to_string())]);
        assert_eq!(c.files, vec![(String::new(), "https://a.ro/F.PDF?x=1".to_string())]);
    }

    #[test]
    fn dates() {
        assert_eq!(seconds("1970-01-02T00:00:01.500Z"), Some(86401));
        assert_eq!(seconds("2026-12-27T02:30:00+02:00"), Some(1798331400));
        assert_eq!(date(1798331400), "27.12.2026");
        assert_eq!(date(seconds("2028-02-29T12:00:00Z").unwrap()), "29.02.2028");
        assert_eq!(seconds("ieri"), None);
    }

    #[test]
    fn attachment_names() {
        assert_eq!(file_name("01 - A", "Fișă: 1.PDF", "https://x.ro/f?id=1"), ("01 - A - Fișă 1".into(), "pdf".into()));
        assert_eq!(file_name("01 - A", "", "https://x.ro/a%20b.zip"), ("01 - A - a b".into(), "zip".into()));
    }
}
