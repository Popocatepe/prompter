//! „Lecție cu lecție”: pornește browserul instalat (Edge, Chrome) cu un profil separat și observă lecțiile deschise de om.
//! Nu navighează, nu apasă nimic și nu citește ce se scrie în pagini.
use crate::net::Net;
use crate::site::{Content, Media};
use crate::{tools, whop};
use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::LazyLock;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};
use url::Url;

static LESSON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/lessons?/|lesn_").unwrap());
const READER: &str = include_str!("cititor.js");

/// O lecție deschisă de om. `key` rămâne același cât timp pagina e aceeași.
pub struct Opened { pub key: String, pub title: String, pub content: Content }

pub enum Next { Lesson(Opened), Nothing, Closed }

#[derive(Default)]
struct Page { frame: String, url: String, key: String, streams: Vec<(String, Media)>, title: String, read: usize, due: Option<Instant> }

pub struct Browser {
    child: Child,
    socket: WebSocket<TcpStream>,
    id: u64,
    /// Sesiunea fiecărui cadru sau worker, legată de pagina din care face parte.
    parent: HashMap<String, String>,
    pages: HashMap<String, Page>,
    asked: HashMap<u64, Ask>,
    /// De când nu mai e nicio filă. Edge poate rămâne pornit în fundal după ce omul închide fereastra.
    empty: Option<Instant>,
    net: Net,
}

/// Ce am cerut browserului pentru o lecție: (sesiunea paginii, lecția).
enum Ask { Cookies(String, String), Text(String, String) }

pub fn profile() -> PathBuf { tools::home().join("browser") }

fn find() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("CURSURI_BROWSER") { return Some(p.into()) }
    let roots = ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"].iter().filter_map(std::env::var_os).map(PathBuf::from).collect::<Vec<_>>();
    ["Microsoft/Edge/Application/msedge.exe", "Google/Chrome/Application/chrome.exe", "BraveSoftware/Brave-Browser/Application/brave.exe"].iter()
        .flat_map(|p| roots.iter().map(move |r| r.join(p))).find(|p| p.exists())
}

/// Numele unui flux video. `None` pentru adrese care nu sunt fluxuri sau sunt doar părți ale unuia văzut deja.
pub fn stream(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    let host = u.host_str()?;
    let path = u.path();
    if !(u.scheme() == "https" || local(url)) || !path.to_ascii_lowercase().ends_with(".m3u8") { return None }
    if host.ends_with(".mux.com") && host != "stream.mux.com" { return None }
    Some(format!("{host}{path}"))
}

/// Doar în teste: adresele serverului local.
fn local(url: &str) -> bool { whop::test_server().is_some_and(|t| url.starts_with(&t)) }

fn on_course(url: &str) -> bool {
    let whop = Url::parse(url).is_ok_and(|u| u.host_str().is_some_and(|h| h == "whop.com" || h.ends_with(".whop.com")));
    (whop || local(url)) && (LESSON.is_match(url) || url.contains("/joined/") || whop::reference(url).is_some())
}

fn key(url: &str) -> String { Url::parse(url).map(|u| format!("{}{}", u.host_str().unwrap_or(""), u.path())).unwrap_or_default() }

impl Browser {
    pub fn open(net: &Net, cancel: &AtomicBool) -> Result<Browser> {
        let exe = find().ok_or_else(|| anyhow!("Nu am găsit Edge sau Chrome pe acest calculator"))?;
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        std::fs::create_dir_all(profile())?;
        let mut c = Command::new(exe);
        c.arg(format!("--remote-debugging-port={port}")).arg(format!("--user-data-dir={}", profile().display())).args(["--no-first-run", "--no-default-browser-check"]);
        if let Ok(extra) = std::env::var("CURSURI_BROWSER_ARGUMENTE") { c.args(extra.split(' ')); }
        let child = c.arg(whop::test_server().unwrap_or(whop::HOME.into()))
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().context("Nu pot porni browserul")?;
        let end = Instant::now() + Duration::from_secs(30);
        let address = loop {
            crate::net::check(cancel)?;
            if let Some(a) = version(port) { break a }
            if Instant::now() > end { bail!("Browserul nu a răspuns. Închide ferestrele lui vechi și încearcă din nou") }
            std::thread::sleep(Duration::from_millis(200));
        };
        let tcp = TcpStream::connect(("127.0.0.1", port))?;
        let (socket, _) = tungstenite::client(address.as_str(), tcp).map_err(|e| anyhow!("Nu mă pot lega de browser: {e}"))?;
        socket.get_ref().set_read_timeout(Some(Duration::from_millis(150)))?;
        let mut b = Browser { child, socket, id: 0, parent: HashMap::new(), pages: HashMap::new(), asked: HashMap::new(), empty: None, net: net.clone() };
        b.attach(None)?;
        Ok(b)
    }

    fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<u64> {
        self.id += 1;
        let mut m = json!({"id": self.id, "method": method, "params": params});
        if let Some(s) = session { m["sessionId"] = s.into() }
        self.socket.send(Message::text(m.to_string()))?;
        Ok(self.id)
    }

    /// Ține pe loc cadrele noi până le pot urmări, ca să nu scap prima cerere a playerului.
    fn attach(&mut self, session: Option<&str>) -> Result<u64> {
        self.send(session, "Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}))
    }

    /// Următoarea lecție de salvat sau `Nothing` dacă deocamdată nu e nimic nou.
    pub fn next(&mut self) -> Next {
        match self.socket.read() {
            Ok(Message::Text(t)) => match serde_json::from_str::<Value>(&t).map(|v| self.message(&v)) {
                Ok(Ok(Some(l))) => return Next::Lesson(l),
                Ok(Err(e)) if e.is::<tungstenite::Error>() => return Next::Closed,
                _ => {}
            },
            Ok(Message::Close(_)) => return Next::Closed,
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => return Next::Closed,
        }
        if self.empty.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) { return Next::Closed }
        let ready: Vec<String> = self.pages.iter().filter(|(_, p)| p.due.is_some_and(|d| d <= Instant::now())).map(|(s, _)| s.clone()).collect();
        for s in ready {
            let Some(p) = self.pages.get_mut(&s) else { continue };
            p.due = None;
            let page = p.key.clone();
            // Întâi cookie-urile, ca fișierele lecției să se poată descărca din aceeași sesiune.
            match self.send(None, "Storage.getCookies", json!({})) { Ok(id) => { self.asked.insert(id, Ask::Cookies(s, page)); } Err(_) => return Next::Closed }
        }
        Next::Nothing
    }

    fn root(&self, session: &str) -> String {
        let mut s = session;
        while let Some(p) = self.parent.get(s) { s = p }
        s.into()
    }

    fn message(&mut self, v: &Value) -> Result<Option<Opened>> {
        let session = v["sessionId"].as_str().unwrap_or("").to_string();
        let p = &v["params"];
        match v["method"].as_str() {
            Some("Target.attachedToTarget") => {
                let s = p["sessionId"].as_str().unwrap_or("").to_string();
                let kind = p["targetInfo"]["type"].as_str().unwrap_or("");
                if kind == "page" { self.empty = None; self.pages.insert(s.clone(), Page { frame: p["targetInfo"]["targetId"].as_str().unwrap_or("").into(), ..Default::default() }); } else if !session.is_empty() { self.parent.insert(s.clone(), session); }
                self.send(Some(&s), "Network.enable", json!({}))?;
                if kind == "page" {
                    self.send(Some(&s), "Page.enable", json!({}))?;
                    self.moved(&s, p["targetInfo"]["url"].as_str().unwrap_or(""));
                }
                if matches!(kind, "page" | "iframe") { self.attach(Some(&s))?; }
                self.send(Some(&s), "Runtime.runIfWaitingForDebugger", json!({}))?;
            }
            Some("Target.detachedFromTarget") => {
                let s = p["sessionId"].as_str().unwrap_or("");
                if self.pages.remove(s).is_some() && self.pages.is_empty() { self.empty = Some(Instant::now()) }
                self.parent.remove(s);
            }
            Some("Page.frameNavigated") if p["frame"]["parentId"].is_null() => self.moved(&session, p["frame"]["url"].as_str().unwrap_or("")),
            Some("Page.navigatedWithinDocument") => { let u = p["url"].as_str().unwrap_or("").to_string(); if self.main(&session, p["frameId"].as_str()) { self.moved(&session, &u) } }
            Some("Network.requestWillBeSent") => self.request(&session, &p["request"]),
            None => match v["id"].as_u64().and_then(|id| self.asked.remove(&id)) {
                Some(Ask::Cookies(s, page)) => {
                    for c in v["result"]["cookies"].as_array().into_iter().flatten() {
                        let (d, n, val) = (c["domain"].as_str().unwrap_or(""), c["name"].as_str().unwrap_or(""), c["value"].as_str().unwrap_or(""));
                        if d.trim_start_matches('.') == "whop.com" || d.ends_with(".whop.com") { self.net.cookie(d, n, val) }
                    }
                    let id = self.send(Some(&s), "Runtime.evaluate", json!({"expression": READER, "returnByValue": true}))?;
                    self.asked.insert(id, Ask::Text(s, page));
                }
                Some(Ask::Text(s, page)) => return Ok(self.opened(&s, &page, &v["result"]["result"]["value"])),
                None => {}
            },
            _ => {}
        }
        Ok(None)
    }

    /// Navigările din interiorul cadrelor nu schimbă lecția. Cadrul principal are același id ca pagina lui.
    fn main(&self, session: &str, frame: Option<&str>) -> bool { self.pages.get(session).is_some_and(|p| Some(p.frame.as_str()) == frame) }

    fn moved(&mut self, session: &str, url: &str) {
        let Some(p) = self.pages.get_mut(session) else { return };
        if key(url) == p.key { return }
        *p = Page { frame: std::mem::take(&mut p.frame), url: url.into(), key: key(url), ..Default::default() };
        // O lecție doar cu text nu cere niciun video, deci o salvez după ce s-a încărcat.
        if on_course(url) && LESSON.is_match(&p.key) { p.due = Some(Instant::now() + Duration::from_secs(6)) }
    }

    fn request(&mut self, session: &str, r: &Value) {
        let url = r["url"].as_str().unwrap_or("");
        let Some(id) = stream(url) else { return };
        let root = self.root(session);
        // Video-urile de prezentare din magazin nu sunt lecții.
        let Some(p) = self.pages.get_mut(&root).filter(|p| on_course(&p.url)) else { return };
        if p.streams.iter().any(|s| s.0 == id) { return }
        let referer = ["Referer", "referer"].iter().find_map(|k| r["headers"][k].as_str()).unwrap_or(whop::HOME).to_string();
        p.streams.push((id, Media::Stream(url.into(), referer)));
        // Titlul lecției apare în pagină puțin după video.
        p.due = Some(Instant::now() + Duration::from_millis(1500));
    }

    fn opened(&mut self, session: &str, at: &str, value: &Value) -> Option<Opened> {
        let p = self.pages.get_mut(session).filter(|p| p.key == at)?;
        let v: Value = serde_json::from_str(value.as_str()?).ok()?;
        let title = v["title"].as_str().map(str::trim).filter(|t| !t.is_empty()).unwrap_or("Lecție").to_string();
        // Altă lecție la aceeași adresă: video-urile celei dinainte nu îi aparțin.
        if !p.title.is_empty() && p.title != title { p.streams.drain(..p.read); }
        p.read = p.streams.len();
        p.title = title.clone();
        let mut content = whop::markdown(v["markdown"].as_str().unwrap_or(""));
        for f in v["files"].as_array().into_iter().flatten() {
            let (Some(u), n) = (f["url"].as_str().filter(|u| u.starts_with("https:") || local(u)), f["name"].as_str().unwrap_or("")) else { continue };
            match content.files.iter_mut().find(|x| x.1 == u) { Some(x) => if x.0.is_empty() { x.0 = n.into() }, None => content.files.push((n.into(), u.into())) }
        }
        content.links.retain(|l| !content.files.iter().any(|f| f.1 == l.1));
        content.media = p.streams.iter().map(|s| s.1.clone()).collect();
        content.page = p.url.clone();
        if content.media.is_empty() && content.body.is_empty() && content.files.is_empty() { return None }
        Some(Opened { key: at.into(), title, content })
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        // Închidere curată, ca browserul să păstreze sesiunea pentru data viitoare.
        let _ = self.send(None, "Browser.close", json!({}));
        for _ in 0..50 { if matches!(self.child.try_wait(), Ok(Some(_))) { return } std::thread::sleep(Duration::from_millis(100)) }
        tools::kill(&mut self.child);
    }
}

fn version(port: u16) -> Option<String> {
    use std::io::{Read, Write};
    let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(500)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    s.write_all(format!("GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").as_bytes()).ok()?;
    let mut t = String::new();
    let mut buf = [0u8; 4096];
    while !t.contains("webSocketDebuggerUrl") || !t.ends_with(['}', '\n']) { match s.read(&mut buf) { Ok(n) if n > 0 => t.push_str(&String::from_utf8_lossy(&buf[..n])), _ => break } }
    let at = t.find("ws://")?;
    t[at..].split('"').next().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_streams() {
        assert_eq!(stream("https://stream.mux.com/AbC.m3u8?token=1").as_deref(), Some("stream.mux.com/AbC.m3u8"));
        assert_eq!(stream("https://manifest-gcp.mux.com/x/rendition.m3u8"), None);
        assert_eq!(stream("https://cdn.x.ro/v/index.M3U8").as_deref(), Some("cdn.x.ro/v/index.M3U8"));
        assert_eq!(stream("http://cdn.x.ro/v/index.m3u8"), None);
        assert_eq!(stream("https://cdn.x.ro/v/seg.ts"), None);
    }
}
