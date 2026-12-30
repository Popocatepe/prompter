//! Citește o platformă Tutor LMS (WordPress) din contul elevului. Doar deschide pagini:
//! nu pornește teste, nu bifează lecții și nu ocolește lecțiile blocate.
use crate::job::{Names, Source};
use crate::names;
use crate::net::{Net, Page};
use anyhow::{Result, anyhow, bail};
use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use std::sync::atomic::AtomicBool;
use std::sync::{LazyLock, Mutex};
use url::Url;

#[derive(Clone, Debug, PartialEq)]
pub struct Course { pub title: String, pub url: String }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind { Lesson, Quiz, Other }

#[derive(Clone, Debug, PartialEq)]
/// `url` e gol la lecțiile pe care platforma le ține blocate.
pub struct Item { pub title: String, pub url: String, pub kind: Kind }

#[derive(Clone, Debug, PartialEq)]
pub struct Module { pub title: String, pub summary: String, pub items: Vec<Item> }

#[derive(Debug)]
pub struct Outline { pub modules: Vec<Module>, pub extra: Vec<(String, String)> }

#[derive(Clone, Debug, PartialEq)]
/// `Stream`: flux HLS și pagina care îl cere.
pub enum Media { Direct(String), Player(String), Stream(String, String) }
impl Media {
    pub fn url(&self) -> &str { match self { Media::Direct(u) | Media::Player(u) | Media::Stream(u, _) => u } }
    pub fn extension(&self) -> String { match self { Media::Direct(u) => names::from_url(u).1, _ => "mp4".into() } }
}

#[derive(Debug, Default)]
pub struct Content {
    pub body: String,
    pub media: Vec<Media>,
    pub files: Vec<(String, String)>,
    pub links: Vec<(String, String)>,
    /// Adresa lecției, dacă platforma are una.
    pub page: String,
    /// Ce a promis platforma, dar nu a dat.
    pub missing: Vec<String>,
}

pub struct Site {
    pub net: Net,
    start: Url,
    user: String,
    pass: String,
    logout: Mutex<Option<String>>,
}

pub fn sel(s: &str) -> Selector { Selector::parse(s).expect("selector") }

pub fn text(e: ElementRef) -> String {
    e.text().collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

fn first<'a>(e: ElementRef<'a>, s: &str) -> Option<ElementRef<'a>> { e.select(&sel(s)).next() }

pub fn absolute(base: &Url, href: &str) -> Option<Url> {
    base.join(href.trim()).ok().filter(|u| matches!(u.scheme(), "http" | "https"))
}

/// Adresa introdusă de om: acceptă și varianta fără `https://`.
pub fn start_url(input: &str) -> Result<Url> {
    let s = input.trim();
    let s = if s.contains("://") { s.to_string() } else { format!("https://{s}") };
    let mut u = Url::parse(&s).ok().filter(|u| u.host_str().is_some_and(|h| h.contains('.')) && matches!(u.scheme(), "http" | "https"))
        .ok_or_else(|| anyhow!("Adresa platformei nu e corectă"))?;
    if u.path() == "/" { u.set_path("/dashboard/courses/") }
    u.set_fragment(None);
    u.set_query(None);
    Ok(u)
}

fn login_form(page: &Page, user: &str, pass: &str) -> Option<(String, Vec<(String, String)>)> {
    let doc = Html::parse_document(&page.html);
    let form = doc.select(&sel("form")).find(|f| first(*f, "input[name=pwd]").is_some())?;
    let base = Url::parse(&page.url).ok()?;
    let action = form.attr("action").filter(|a| !a.is_empty()).and_then(|a| absolute(&base, a)).unwrap_or(base);
    let mut fields: Vec<(String, String)> = form.select(&sel("input[type=hidden][name]"))
        .map(|i| (i.attr("name").unwrap_or("").to_string(), i.attr("value").unwrap_or("").to_string())).collect();
    fields.push(("log".into(), user.into()));
    fields.push(("pwd".into(), pass.into()));
    Some((action.into(), fields))
}

fn login_error(html: &str) -> String {
    let doc = Html::parse_document(html);
    doc.select(&sel("#login_error, .tutor-alert, .tutor-alert-text, [class*=error]")).map(text)
        .find(|t| t.chars().count() > 5)
        .map(|t| {
            let t = t.trim_start_matches("Error:").trim_start_matches("Eroare:");
            let end = ["Lost your password", "Ți-ai uitat parola", "Ai uitat parola", "Ţi-ai uitat parola"].iter().filter_map(|m| t.find(m)).min().unwrap_or(t.len());
            t[..end].trim().chars().take(220).collect()
        })
        .unwrap_or_else(|| "Platforma nu a acceptat datele. Verifică utilizatorul și parola".into())
}

impl Site {
    pub fn login(start: Url, user: &str, pass: &str, cancel: &AtomicBool) -> Result<(Site, Vec<Course>)> {
        let site = Site { net: Net::new(), start, user: user.trim().into(), pass: pass.into(), logout: Mutex::new(None) };
        let first = site.net.get(site.start.as_str(), cancel)?;
        let page = site.sign_in(first)?;
        let courses = site.courses(page, cancel)?;
        Ok((site, courses))
    }

    fn sign_in(&self, page: Page) -> Result<Page> {
        let Some((action, form)) = login_form(&page, &self.user, &self.pass) else { return Ok(page) };
        // Parola pleacă doar către platforma aleasă, niciodată prin alt domeniu.
        let target = Url::parse(&action)?;
        if target.host_str() != self.start.host_str() || (self.start.scheme() == "https" && target.scheme() != "https") {
            bail!("Pagina de login trimite parola către alt site ({}). M-am oprit", target.host_str().unwrap_or("?"));
        }
        let after = self.net.post(&action, &form)?;
        if login_form(&after, "", "").is_some() { bail!("{}", login_error(&after.html)) }
        let doc = Html::parse_document(&after.html);
        let base = Url::parse(&after.url)?;
        *self.logout.lock().unwrap() = doc.select(&sel("a[href*='logout']"))
            .find_map(|a| absolute(&base, a.attr("href")?)).filter(|u| u.host_str() == self.start.host_str()).map(String::from);
        Ok(after)
    }

    /// Închide sesiunea, ca să nu rămână ocupat un loc dacă platforma limitează dispozitivele.
    pub fn logout(&self) {
        if let Some(u) = self.logout.lock().unwrap().take() { let _ = self.net.get(&u, &AtomicBool::new(false)); }
    }

    /// Deschide o pagină; dacă sesiunea a expirat, se loghează din nou o singură dată.
    pub fn open(&self, url: &str, cancel: &AtomicBool) -> Result<Page> {
        let page = self.net.get(url, cancel)?;
        if login_form(&page, "", "").is_none() { return Ok(page) }
        self.sign_in(page)?;
        let page = self.net.get(url, cancel)?;
        if login_form(&page, "", "").is_some() { bail!("Platforma cere din nou login pentru această pagină") }
        Ok(page)
    }

    fn courses(&self, mut page: Page, cancel: &AtomicBool) -> Result<Vec<Course>> {
        if !page.url.contains("/dashboard") { page = self.open(self.start.as_str(), cancel)? }
        let mut all = parse_courses(&page);
        for n in 2..=50 {
            let mut u = self.start.clone();
            u.query_pairs_mut().append_pair("current_page", &n.to_string());
            if all.is_empty() || !page.html.contains("current_page=") { break }
            let more: Vec<Course> = parse_courses(&self.open(u.as_str(), cancel)?).into_iter().filter(|c| !all.contains(c)).collect();
            if more.is_empty() { break }
            all.extend(more);
        }
        if all.is_empty() { bail!("Login reușit, dar nu văd niciun curs la adresa {}", self.start) }
        Ok(all)
    }

}

impl Source for Site {
    fn net(&self) -> &Net { &self.net }
    fn names(&self) -> Names { Names::Tutor }
    fn leave(&self) { self.logout() }

    fn lesson(&self, item: &Item, cancel: &AtomicBool) -> Result<Option<Content>> {
        let page = self.open(&item.url, cancel)?;
        match parse_content(&page, item.kind) {
            Some(c) => Ok(Some(Content { page: page.url, ..c })),
            None if item.kind == Kind::Lesson => bail!("{LOCKED}{}", reason(&page)),
            None => Ok(None),
        }
    }

    fn outline(&self, course: &Course, cancel: &AtomicBool) -> Result<Outline> {
        let page = self.open(&course.url, cancel)?;
        if let Some(o) = parse_outline(&page) { return Ok(o) }
        // Pagina de prezentare a cursului: lista completă apare abia într-o lecție.
        let base = Url::parse(&page.url)?;
        let lesson = {
            let doc = Html::parse_document(&page.html);
            doc.select(&sel(".tutor-course-content-list-item a[href], a[href*='/lesson'], a[href*='/quizzes/']"))
                .filter_map(|a| absolute(&base, a.attr("href")?))
                .find(|u| u.host_str() == base.host_str() && u.path() != base.path()).map(String::from)
        }.ok_or_else(|| anyhow!("Nu am acces la lecțiile cursului „{}”", course.title))?;
        parse_outline(&self.open(&lesson, cancel)?).ok_or_else(|| anyhow!("Nu recunosc lista de module a cursului „{}”", course.title))
    }
}

static NAVIGATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"location\.href\s*=\s*'([^']+)'").unwrap());

fn parse_courses(page: &Page) -> Vec<Course> {
    let doc = Html::parse_document(&page.html);
    let Ok(base) = Url::parse(&page.url) else { return vec![] };
    let mut out: Vec<Course> = vec![];
    for card in doc.select(&sel(".tutor-progress-card, .tutor-course-card, .tutor-mycourse-wrap")) {
        let by_script = card.attr("x-data").and_then(|x| NAVIGATE.captures(x)).map(|c| c[1].replace("\\/", "/"));
        let by_link = || card.select(&sel("a[href]")).filter_map(|a| a.attr("href")).find(|h| !h.starts_with('#')).map(str::to_string);
        let Some(url) = by_script.or_else(by_link).and_then(|h| absolute(&base, &h)) else { continue };
        let title = first(card, ".tutor-progress-card-title, .tutor-course-name, h2, h3, h4").map(text).unwrap_or_default();
        let c = Course { title, url: url.into() };
        if !c.title.is_empty() && !out.iter().any(|o| o.url == c.url) { out.push(c) }
    }
    out
}

fn kind(url: &str) -> Kind {
    let path = Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default();
    if path.contains("/quiz") || path.contains("/tutor_quiz") { Kind::Quiz }
    else if ["/assignment", "/zoom", "/google-meet", "/tutor_assignments"].iter().any(|k| path.contains(k)) { Kind::Other }
    else { Kind::Lesson }
}

fn parse_outline(page: &Page) -> Option<Outline> {
    let doc = Html::parse_document(&page.html);
    let base = Url::parse(&page.url).ok()?;
    let root = doc.root_element();
    // (modul, titlul modulului, rezumat, lecție, titlul lecției): interfața Tutor 4, apoi cea veche.
    let layouts = [
        (".tutor-learning-nav-topic", ".tutor-learning-nav-header-title", ".tutor-learning-nav-header-summary", "a.tutor-learning-nav-item[href]", ""),
        (".tutor-course-topic", ".tutor-course-topic-title", ".tutor-course-topic-title .tooltip-txt", ".tutor-course-topic-item a[href]", ".tutor-course-topic-item-title"),
    ];
    for (topic, name, summary, item, item_title) in layouts {
        let modules: Vec<Module> = root.select(&sel(topic)).map(|t| {
            let title = first(t, name).map(|n| n.attr("title").map(str::to_string).filter(|s| !s.is_empty()).unwrap_or_else(|| text(n))).unwrap_or_default();
            let items = t.select(&sel(item)).filter_map(|a| {
                // Interfața veche pune „#” la lecțiile blocate; fără verificare s-ar salva pagina curentă sub titlul lor.
                let href = a.attr("href")?.trim();
                let url: String = if href.starts_with('#') { String::new() } else { absolute(&base, href)?.into() };
                let title = if item_title.is_empty() { a.attr("title").map(str::to_string) } else { first(a, item_title).map(text) };
                Some(Item { title: title.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| text(a)), kind: kind(&url), url })
            }).collect();
            // Interfața veche ține rezumatul în interiorul titlului.
            let summary = first(t, summary).map(text).unwrap_or_default();
            let title = title.strip_suffix(summary.as_str()).map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&title).to_string();
            Module { title, summary, items }
        }).collect();
        if modules.iter().all(|m| m.items.is_empty()) { continue }
        let extra = root.select(&sel("a.tutor-learning-pages-item[href]")).filter_map(|a| {
            let u = absolute(&base, a.attr("href")?)?;
            let sub = u.query_pairs().find(|(k, _)| k == "subpage")?.1.into_owned();
            let name = match sub.as_str() { "course-info" => "Despre curs", "announcements" => "Anunțuri", "resources" => "Resurse", _ => return None };
            Some((name.to_string(), String::from(course_page(&base, u))))
        }).fold(vec![], |mut v: Vec<(String, String)>, x| { if !v.contains(&x) { v.push(x) } v });
        return Some(Outline { modules, extra });
    }
    None
}

pub const DOCS: &[&str] = &["pdf", "doc", "docx", "xls", "xlsx", "xlsm", "csv", "ppt", "pptx", "odt", "ods", "odp", "rtf", "txt", "epub", "zip", "rar", "7z", "psd", "ai", "ics"];
pub const VIDEO: &[&str] = &["mp4", "m4v", "webm", "mov", "mkv", "mp3", "m4a", "wav", "ogg", "ogv", "aac"];
const PLAYERS: &[&str] = &["youtube.com", "youtu.be", "youtube-nocookie.com", "vimeo.com", "mediadelivery.net", "b-cdn.net", "wistia.com", "wistia.net", "loom.com",
    "dailymotion.com", "streamable.com", "jwplayer.com", "jwplatform.com", "cloudflarestream.com", "videodelivery.net", "vidyard.com", "kinescope.io", "gumlet.io",
    "facebook.com", "drive.google.com", "spotlightr.com", "bitchute.com", "rumble.com", "vdocipher.com", "sproutvideo.com", "voomly.com", "adilo.com"];

static YOUTUBE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:youtube(?:-nocookie)?\.com/(?:embed/|shorts/|live/|watch\?(?:[^#]*&)?v=)|youtu\.be/)([A-Za-z0-9_-]{11})").unwrap());

fn media(url: Url) -> Media {
    if let Some(c) = YOUTUBE.captures(url.as_str()) { return Media::Player(format!("https://www.youtube.com/watch?v={}", &c[1])) }
    let (_, ext) = names::from_url(url.as_str());
    if VIDEO.contains(&ext.as_str()) { Media::Direct(url.into()) } else { Media::Player(url.into()) }
}

pub fn is_player(u: &Url) -> bool {
    let h = u.host_str().unwrap_or("");
    PLAYERS.iter().any(|p| h == *p || h.ends_with(&format!(".{p}")))
}

fn push<T: PartialEq>(v: &mut Vec<T>, x: T) { if !v.contains(&x) { v.push(x) } }

/// Tutor leagă paginile cursului de pagina „toate cursurile” din setările platformei, care poate fi greșită (404).
/// Adresa lecției arată unde e cursul de fapt.
fn course_page(base: &Url, mut u: Url) -> Url {
    let Some(slug) = u.path_segments().and_then(|s| s.rev().find(|p| !p.is_empty()).map(str::to_string)) else { return u };
    let path = format!("{}/", base.path().trim_end_matches('/'));
    if let Some(i) = path.find(&format!("/{slug}/")) { u.set_path(&path[..i + slug.len() + 2]) }
    u
}

/// Ce scrie platforma pe o lecție blocată: de obicei data sau lecția care trebuie terminată întâi.
fn reason(page: &Page) -> String {
    let doc = Html::parse_document(&page.html);
    let said = first(doc.root_element(), ROOT).map(|root| {
        let mut parts: Vec<String> = vec![];
        for e in root.select(&sel("p, h1, h2, h3, h4, h5, li, .tutor-alert")) {
            if e.ancestors().take_while(|a| a.id() != root.id()).filter_map(ElementRef::wrap).any(|a| a.value().classes().any(|k| k.contains("footer") || k.contains("header") || k.starts_with("tutor-comment"))) { continue }
            let t = text(e);
            if t.chars().count() > 3 && !parts.iter().any(|p| p.contains(&t)) { parts.push(t) }
        }
        parts.join(" ")
    }).unwrap_or_default();
    if said.is_empty() { String::new() } else { format!(". Platforma spune: „{}”", said.chars().take(250).collect::<String>()) }
}

/// Conținutul curat al unei bucăți de pagină.
pub fn fragment(page: &Page, selector: &str) -> String {
    let (doc, mut out) = (Html::parse_document(&page.html), String::new());
    if let (Some(e), Ok(base)) = (first(doc.root_element(), selector), Url::parse(&page.url)) { write_children(e, &base, &mut out) }
    out.trim().to_string()
}

pub const LOCKED: &str = "Lecția nu e deschisă pentru contul tău. Când se deschide, pornește din nou descărcarea";
/// Numele linkului spre ceva inclus în pagină (iframe).
pub const EMBED: &str = "Conținut inclus în lecție";
const ROOT: &str = ".tutor-learning-area-content, .tutor-lesson-content, #tutor-single-entry-content, .tutor-course-single-content-wrapper";
const BODY: &str = ".tutor-lesson-wrapper, .tutor-lesson-content-area, .tutor-course-spotlight-tab .tutor-tab-item";

/// Conținutul unei lecții. `None` înseamnă că platforma nu arată conținutul (blocată sau fără acces).
pub fn parse_content(page: &Page, kind: Kind) -> Option<Content> {
    let doc = Html::parse_document(&page.html);
    let base = Url::parse(&page.url).ok()?;
    let root = first(doc.root_element(), ROOT)?;
    let mut c = Content::default();
    let lesson = root.select(&sel(BODY)).next();
    let has_player = first(root, ".tutor-video-player, .tutor-lesson-video-wrapper, video, iframe").is_some();
    // O lecție deschisă, dar fără text, are totuși cadrul cu file; la cele blocate îl înlocuiește mesajul platformei.
    let frame = first(root, ".tutor-lesson-content-tab");
    if kind == Kind::Lesson && lesson.is_none() && !has_player && frame.is_none() { return None }

    for e in root.select(&sel("video[src], video source[src], audio[src], audio source[src], iframe, [data-settings], [data-plyr-embed-id], [data-vimeo-url], [data-vimeo-id]")) {
        match e.value().name() {
            "iframe" => {
                let src = ["data-src", "data-lazy-src", "data-litespeed-src", "src"].iter().find_map(|a| e.attr(a).filter(|s| !s.is_empty() && !s.starts_with("about:") && !s.starts_with("data:")));
                let Some(u) = src.and_then(|s| absolute(&base, s)) else { continue };
                let in_player = e.ancestors().filter_map(ElementRef::wrap).any(|a| a.value().classes().any(|k| k == "tutor-video-player" || k == "tutor-lesson-video-wrapper"));
                if in_player || is_player(&u) { push(&mut c.media, media(u)) } else { push(&mut c.links, (EMBED.into(), u.into())) }
            }
            "video" | "source" | "audio" => if let Some(u) = e.attr("src").and_then(|s| absolute(&base, s)) { push(&mut c.media, media(u)) },
            _ => {
                if let Some(id) = e.attr("data-plyr-embed-id") {
                    let u = if id.contains("://") { id.to_string() } else if e.attr("data-plyr-provider") == Some("vimeo") { format!("https://player.vimeo.com/video/{id}") } else { format!("https://youtu.be/{id}") };
                    if let Some(u) = absolute(&base, &u) { push(&mut c.media, media(u)) }
                }
                if let Some(u) = e.attr("data-vimeo-url").map(str::to_string).or_else(|| e.attr("data-vimeo-id").map(|i| format!("https://player.vimeo.com/video/{i}"))).and_then(|u| absolute(&base, &u)) {
                    push(&mut c.media, media(u));
                }
                if let Some(s) = e.attr("data-settings").and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()) {
                    for u in elementor_videos(&s).iter().filter_map(|u| absolute(&base, u)) { push(&mut c.media, media(u)) }
                }
            }
        }
    }
    for card in root.select(&sel(".tutor-attachment-card, .tutor-lesson-attachments .tutor-card, .tutor-course-attachments .tutor-card")) {
        let t = first(card, ".tutor-attachment-card-title, .tutor-card-title, .tutor-fs-6").map(text).unwrap_or_default();
        let Some(href) = card.select(&sel("a[href]")).find_map(|a| a.attr("href")) else { continue };
        if href.trim().is_empty() {
            c.missing.push(no_file(&t));
            continue;
        }
        let Some(u) = absolute(&base, href) else { continue };
        if !c.files.iter().any(|f| f.1 == u.as_str()) { c.files.push((t, u.into())) }
    }
    let body = lesson.unwrap_or(root);
    for a in body.select(&sel("a[href]")) {
        let href = a.attr("href").unwrap_or("");
        if href.starts_with('#') { continue }
        let Some(u) = absolute(&base, href) else { continue };
        let ext = names::from_url(u.as_str()).1;
        if DOCS.contains(&ext.as_str()) { if !c.files.iter().any(|f| f.1 == u.as_str()) { c.files.push((text(a), u.into())) } }
        else if VIDEO.contains(&ext.as_str()) { push(&mut c.media, media(u)) }
        else if !c.links.iter().any(|l| l.1 == u.as_str()) { c.links.push((text(a), u.into())) }
    }
    // Imaginea lecției stă în afara textului.
    for i in root.select(&sel(".tutor-lesson-image-wrapper")) { write_children(i, &base, &mut c.body) }
    write_children(body, &base, &mut c.body);
    c.body = c.body.trim().to_string();
    Some(c)
}

fn elementor_videos(v: &serde_json::Value) -> Vec<String> {
    let get = |k: &str| match &v[k] { serde_json::Value::String(s) => Some(s.clone()), o => o["url"].as_str().map(str::to_string) }.filter(|s| !s.is_empty());
    let keys: &[&str] = match v["video_type"].as_str() { Some("youtube") => &["youtube_url"], Some("vimeo") => &["vimeo_url"], Some("dailymotion") => &["dailymotion_url"], Some("hosted") => &["hosted_url", "external_url"], _ => &["youtube_url", "vimeo_url", "hosted_url"] };
    keys.iter().filter_map(|k| get(k)).collect()
}

/// Un nume cu „()” la final e un atașament șters: platforma nu-i mai știe tipul.
pub fn no_file(name: &str) -> String {
    format!("Fișierul „{}”: platforma îi arată numele, dar nu mai are fișierul. Cere-l de la cine ține cursul", name.trim().trim_end_matches("()").trim())
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

const KEEP: &[&str] = &["p", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "strong", "b", "em", "i", "u", "s", "del", "mark", "small", "sub", "sup", "br", "hr", "blockquote",
    "pre", "code", "table", "thead", "tbody", "tfoot", "tr", "td", "th", "caption", "dl", "dt", "dd", "figure", "figcaption", "div", "details", "summary"];
const DROP: &[&str] = &["script", "style", "noscript", "template", "form", "input", "button", "select", "textarea", "svg", "iframe", "video", "audio", "object", "nav", "link", "meta"];
const DROP_CLASS: &[&str] = &["tutor-learning-area-footer", "tutor-tabs-nav", "tutor-lesson-video-wrapper", "tutor-video-player", "tutor-attachment-card", "tutor-lesson-exercise-files", "tutor-modal", "tutor-popover", "tutor-btn"];

/// Păstrează doar marcaje sigure: fără scripturi, stiluri, formulare sau playere.
fn write_children(e: ElementRef, base: &Url, out: &mut String) {
    for child in e.children() {
        match child.value() {
            Node::Text(t) => out.push_str(&escape(t)),
            Node::Element(_) => {
                let Some(c) = ElementRef::wrap(child) else { continue };
                let name = c.value().name();
                if DROP.contains(&name) || c.value().classes().any(|k| DROP_CLASS.contains(&k) || k.starts_with("tutor-comment")) { continue }
                match name {
                    "br" | "hr" => { out.push_str(&format!("<{name}>")); }
                    "img" => {
                        let src = ["data-src", "data-lazy-src", "src"].iter().find_map(|a| c.attr(a).filter(|s| !s.is_empty() && !s.starts_with("data:")));
                        if let Some(u) = src.and_then(|s| absolute(base, s)) {
                            out.push_str(&format!("<img src=\"{}\" alt=\"{}\">", escape(u.as_str()), escape(c.attr("alt").unwrap_or(""))));
                        }
                    }
                    "a" => {
                        let href = c.attr("href").unwrap_or("");
                        let safe = if href.starts_with("mailto:") || href.starts_with("tel:") { Some(href.to_string()) } else if href.starts_with('#') { None } else { absolute(base, href).map(String::from) };
                        if let Some(h) = &safe { out.push_str(&format!("<a href=\"{}\">", escape(h))) }
                        write_children(c, base, out);
                        if safe.is_some() { out.push_str("</a>") }
                    }
                    n if KEEP.contains(&n) => {
                        let span: String = ["colspan", "rowspan"].iter().filter_map(|a| c.attr(a).and_then(|v| v.parse::<u32>().ok()).map(|v| format!(" {a}=\"{v}\""))).collect();
                        out.push_str(&format!("<{n}{span}>"));
                        write_children(c, base, out);
                        out.push_str(&format!("</{n}>"));
                    }
                    _ => write_children(c, base, out),
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(html: &str) -> Page { Page { url: "https://scoala.ro/courses/a/lesson/b/".into(), html: html.into() } }

    #[test]
    fn address() {
        assert_eq!(start_url("scoala.ro").unwrap().as_str(), "https://scoala.ro/dashboard/courses/");
        assert_eq!(start_url(" https://scoala.ro/dashboard/courses/?x=1#y ").unwrap().as_str(), "https://scoala.ro/dashboard/courses/");
        assert!(start_url("ceva").is_err() && start_url("").is_err() && start_url("file:///c:/x").is_err());
    }

    #[test]
    fn course_pages_follow_the_lesson() {
        let fix = |base: &str, u: &str| String::from(course_page(&Url::parse(base).unwrap(), Url::parse(u).unwrap()));
        assert_eq!(fix("https://s.ro/courses/curs-a/lessons/x/", "https://s.ro/cont/profil/curs-a?subpage=resources"), "https://s.ro/courses/curs-a/?subpage=resources");
        assert_eq!(fix("https://s.ro/courses/curs-a", "https://s.ro/courses/curs-a/?subpage=x"), "https://s.ro/courses/curs-a/?subpage=x");
        assert_eq!(fix("https://s.ro/lessons/x/", "https://s.ro/toate/curs-a?subpage=x"), "https://s.ro/toate/curs-a?subpage=x");
    }

    #[test]
    fn locked_and_empty_lessons() {
        let frame = |inner: &str| page(&format!(r#"<div class="tutor-has-site-header"><div class="tutor-learning-area-content"><div class="tutor-lesson-content">{inner}</div><div class="tutor-learning-area-footer"><p>Înapoi</p></div></div></div>"#));
        let locked = frame("<div class='drip'><h4>Blocată</h4><p>Termină întâi testul</p></div>");
        assert!(parse_content(&locked, Kind::Lesson).is_none());
        assert_eq!(reason(&locked), ". Platforma spune: „Blocată Termină întâi testul”");
        let files = r#"<div class="tutor-lesson-content-tab"><div class="tutor-attachment-card"><div class="tutor-attachment-card-title">Fișa (pdf)</div><a href="/f.pdf"></a></div><div class="tutor-attachment-card"><div class="tutor-attachment-card-title">Ochi ()</div><a href=""></a></div></div>"#;
        let c = parse_content(&frame(files), Kind::Lesson).unwrap();
        assert_eq!(c.files, vec![("Fișa (pdf)".into(), "https://scoala.ro/f.pdf".into())]);
        assert!(c.missing.len() == 1 && c.missing[0].contains("„Ochi”"), "{:?}", c.missing);
    }

    #[test]
    fn unsafe_markup_is_removed() {
        let c = parse_content(&page(r#"<div class="tutor-learning-area-content"><div class="tutor-lesson-wrapper"><p onclick="x()">A &amp; B<script>alert(1)</script></p>
            <a href="javascript:alert(1)">rău</a><a href="/x">bun</a><a href="f/Plan%20A.docx">Plan</a><img src="data:image/gif;base64,AA" data-src="/p.png" onerror="x()"></div></div>"#), Kind::Lesson).unwrap();
        assert!(c.body.contains("<p>A &amp; B</p>") && c.body.contains(r#"<a href="https://scoala.ro/x">bun</a>"#) && c.body.contains(r#"<img src="https://scoala.ro/p.png" alt="">"#), "{}", c.body);
        assert!(!c.body.contains("alert") && !c.body.contains("onclick") && !c.body.contains("onerror"));
        assert_eq!(c.files, vec![("Plan".into(), "https://scoala.ro/courses/a/lesson/b/f/Plan%20A.docx".into())]);
        assert_eq!(c.links, vec![("bun".into(), "https://scoala.ro/x".into())]);
    }

    #[test]
    fn finds_every_kind_of_video() {
        let c = parse_content(&page(r#"<div class="tutor-learning-area-content"><div class="tutor-lesson-video-wrapper"><div class="tutor-video-player"><iframe src="https://www.youtube.com/embed/jNQXAC9IVRw?rel=0"></iframe></div></div>
            <div class="tutor-lesson-wrapper"><video><source src="/a.mp4"></video><iframe data-src="https://player.vimeo.com/video/123?h=abc" src="about:blank"></iframe><iframe src="https://docs.google.com/document/d/1/preview"></iframe>
            <div class="elementor-widget-video" data-settings="{&quot;youtube_url&quot;:&quot;https:\/\/youtu.be\/jNQXAC9IVRw&quot;,&quot;video_type&quot;:&quot;youtube&quot;}"></div>
            <div data-settings="{&quot;video_type&quot;:&quot;hosted&quot;,&quot;hosted_url&quot;:{&quot;url&quot;:&quot;https:\/\/scoala.ro\/b.mp4&quot;}}"></div></div></div>"#), Kind::Lesson).unwrap();
        assert_eq!(c.media, vec![Media::Player("https://www.youtube.com/watch?v=jNQXAC9IVRw".into()), Media::Direct("https://scoala.ro/a.mp4".into()),
            Media::Player("https://player.vimeo.com/video/123?h=abc".into()), Media::Direct("https://scoala.ro/b.mp4".into())]);
        assert_eq!(c.links.len(), 1);
    }

    #[test]
    fn older_layout_and_locked_lessons() {
        let o = parse_outline(&page(r#"<div class="tutor-course-topic"><div class="tutor-course-topic-title">Modul <div><span class="tooltip-txt">Pe scurt</span></div></div><div class="tutor-course-topic-summary">0/2</div><div class="tutor-course-topic-item"><a href="/courses/a/lesson/x/"><span class="tutor-course-topic-item-title">Lecția X</span><span>3:10</span></a></div>
            <div class="tutor-course-topic-item"><a href="/courses/a/quizzes/q/"><span class="tutor-course-topic-item-title">Test</span></a></div></div>"#)).unwrap();
        assert_eq!((o.modules[0].title.as_str(), o.modules[0].summary.as_str()), ("Modul", "Pe scurt"));
        assert_eq!(o.modules[0].items.iter().map(|i| (i.title.as_str(), i.kind)).collect::<Vec<_>>(), vec![("Lecția X", Kind::Lesson), ("Test", Kind::Quiz)]);
        assert!(parse_content(&page("<div class='tutor-learning-area-content'><p>Lecția se deschide pe 3 martie</p></div>"), Kind::Lesson).is_none());
        assert!(parse_content(&page("<p>Înscrie-te</p>"), Kind::Lesson).is_none());
        let o = parse_outline(&page(r##"<div class="tutor-course-topic"><div class="tutor-course-topic-item"><a href="/courses/a/lesson/x/"><span class="tutor-course-topic-item-title">X</span></a></div>
            <div class="tutor-course-topic-item"><a href="#"><span class="tutor-course-topic-item-title">Blocată</span></a></div></div>"##)).unwrap();
        assert_eq!(o.modules[0].items[1], Item { title: "Blocată".into(), url: String::new(), kind: Kind::Lesson });
    }

    #[test]
    fn password_never_leaves_the_site() {
        let site = Site { net: Net::new(), start: start_url("https://scoala.ro").unwrap(), user: "u".into(), pass: "p".into(), logout: Mutex::new(None) };
        let e = site.sign_in(page(r#"<form action="https://altul.ro/x"><input name="pwd"></form>"#)).err().unwrap();
        assert!(e.to_string().contains("altul.ro"));
    }
}
