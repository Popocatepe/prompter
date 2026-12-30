//! Documentele din linkuri: Google Drive și Docs, Dropbox, vizualizatoare Office sau orice link care duce la un fișier.
//! Ia doar ce e public: nu folosește contul Google al omului și nu ocolește documentele cu descărcarea oprită.
use crate::names::from_url;
use crate::net::{Head, Net, check};
use crate::site::{self, DOCS, Media, VIDEO, absolute, is_player};
use crate::slides::{self, Deck};
use anyhow::Result;
use scraper::Html;
use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use url::Url;

const IMAGES: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "svg", "heic", "bmp", "tif", "tiff"];
const PROGRAMS: &[&str] = &["exe", "msi", "msix", "bat", "cmd", "com", "scr", "pif", "js", "jse", "vbs", "vbe", "wsf", "hta", "ps1", "jar", "lnk", "reg", "apk", "dll", "iso", "img"];
const FOLDER_LIMIT: usize = 300;

pub enum Found {
    /// `name` e gol dacă serverul nu spune cum se numește fișierul.
    File { url: String, name: String, ext: String },
    Video { media: Media, name: String },
    /// Un folder Google Drive: (nume, adresă) și dacă lista e completă.
    Folder(Vec<(String, String)>, bool),
    /// Un document Google publicat ca pagină web: textul lui.
    Text(String),
    /// O prezentare Google publicată ca pagină web și adresa ei.
    Slides(Box<Deck>, String),
    /// Pagină obișnuită: rămâne link.
    Page,
    Refused(String),
}

#[derive(Debug, PartialEq)]
enum Target { Get(String), Google(String), Folder(String), Published(String), Slides(String), Skip }

/// Ține minte linkurile care duc la pagini obișnuite: se repetă des de la o lecție la alta.
#[derive(Default)]
pub struct Links { pages: Mutex<HashSet<String>> }

fn param(u: &Url, key: &str) -> Option<String> { u.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned()) }

fn host(u: &Url) -> &str { let h = u.host_str().unwrap_or(""); h.strip_prefix("www.").unwrap_or(h) }

pub fn is_google(u: &Url) -> bool { matches!(host(u), "drive.google.com" | "docs.google.com" | "drive.usercontent.google.com") }

/// Documentul din spatele unui vizualizator (Google Viewer, Office Online, PDF.js).
fn inner(u: &Url) -> Option<Url> {
    let viewer = match host(u) {
        "docs.google.com" | "drive.google.com" => ["/viewer", "/gview", "/viewerng/viewer"].contains(&u.path()),
        "view.officeapps.live.com" => true,
        _ => false,
    };
    ["url", "src", "file", "pdf"].iter().find_map(|k| absolute(u, &param(u, k)?).filter(|x| x != u && (viewer || DOCS.contains(&from_url(x.as_str()).1.as_str()))))
}

/// `own`: platforma cursului. Acolo un link poate fi și o acțiune, deci se deschid doar fișierele.
fn target(u: &Url, own: &str) -> Target {
    let parts: Vec<&str> = u.path_segments().map(|s| s.collect()).unwrap_or_default();
    let after = |w: &str| parts.iter().position(|p| *p == w).and_then(|i| parts.get(i + 1)).filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')).copied();
    let key = param(u, "resourcekey").map(|k| format!("&resourcekey={}", url::form_urlencoded::byte_serialize(k.as_bytes()).collect::<String>())).unwrap_or_default();
    if is_google(u) {
        for (kind, export) in [("document", "export?format=docx"), ("spreadsheets", "export?format=xlsx"), ("presentation", "export/pptx?")] {
            if !parts.contains(&kind) { continue }
            let base = format!("https://docs.google.com/{kind}/d");
            return match (after("d"), after("e")) {
                (Some("e"), Some(id)) => match kind {
                    "spreadsheets" => Target::Google(format!("{base}/e/{id}/pub?output=xlsx")),
                    "document" => Target::Published(format!("{base}/e/{id}/pub")),
                    _ => Target::Slides(format!("{base}/e/{id}/pub")),
                },
                (Some(id), _) => Target::Google(format!("{base}/{id}/{export}{key}").replace("?&", "?")),
                _ => Target::Skip,
            };
        }
        if let Some(id) = after("folders") { return Target::Folder(id.into()) }
        let id = param(u, "id").filter(|i| i.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') && !i.is_empty());
        if let (true, Some(id)) = (u.path().ends_with("folderview"), &id) { return Target::Folder(id.clone()) }
        return match after("d").filter(|_| parts.contains(&"file")).map(str::to_string).or(id) {
            Some(id) => Target::Google(format!("https://drive.google.com/uc?export=download&id={id}{key}")),
            None => Target::Skip,
        };
    }
    if host(u) == own { return if u.path().contains("/wp-content/uploads/") || u.path().starts_with("/download/") { Target::Get(u.to_string()) } else { Target::Skip } }
    if is_player(u) { return Target::Skip }
    let with = |k: &str| {
        let mut n = u.clone();
        let rest: Vec<(String, String)> = u.query_pairs().filter(|(q, _)| q != k).map(|(a, b)| (a.into_owned(), b.into_owned())).collect();
        n.query_pairs_mut().clear().extend_pairs(rest).append_pair(k, "1");
        Target::Get(n.into())
    };
    if host(u) == "dropbox.com" { return with("dl") }
    if host(u).ends_with(".sharepoint.com") && u.path().starts_with("/:") { return with("download") }
    Target::Get(u.to_string())
}

/// Tipul fișierului: din nume, apoi din primii octeți, apoi din ce spune serverul.
fn extension(name: &str, h: &Head) -> String {
    let named = from_url(&format!("https://x/{}", name.replace(['/', '?', '#', '%'], " "))).1;
    let known = |e: &str| [DOCS, VIDEO, IMAGES, PROGRAMS].iter().any(|l| l.contains(&e));
    if known(&named) { return named }
    let f = h.first.as_slice();
    let has = |s: &[u8]| f.windows(s.len()).any(|w| w == s);
    let magic = match f {
        _ if f.starts_with(b"%PDF") => "pdf",
        _ if f.starts_with(b"PK\x03\x04") => if has(b"word/") { "docx" } else if has(b"xl/") { "xlsx" } else if has(b"ppt/") { "pptx" } else { "" },
        _ if f.starts_with(b"{\\rtf") => "rtf",
        _ if f.starts_with(b"\x89PNG") => "png",
        _ if f.starts_with(b"\xff\xd8\xff") => "jpg",
        _ if f.starts_with(b"GIF8") => "gif",
        _ if f.starts_with(b"RIFF") && f.get(8..12) == Some(b"WEBP") => "webp",
        _ if f.starts_with(b"ID3") => "mp3",
        _ if f.starts_with(b"\x1a\x45\xdf\xa3") => "webm",
        _ if f.starts_with(b"MZ") => "exe",
        _ if f.get(4..8) == Some(b"ftyp") => if matches!(f.get(8..12), Some(b"heic" | b"mif1" | b"heix")) { "heic" } else { "mp4" },
        _ => "",
    };
    if !magic.is_empty() { return magic.into() }
    let kind = h.kind.split(';').next().unwrap_or("").trim();
    let by_kind = match kind {
        "application/pdf" => "pdf",
        "application/msword" => "doc",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.ms-powerpoint" => "ppt",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "application/zip" | "application/x-zip-compressed" => "zip",
        "application/epub+zip" => "epub",
        "text/csv" => "csv",
        _ if f.starts_with(b"PK\x03\x04") => "zip",
        _ => "",
    };
    // Un nume ca „plan.dwg” e de încredere doar dacă serverul chiar trimite un fișier.
    if by_kind.is_empty() && kind == "application/octet-stream" && !named.is_empty() && !named.chars().all(|c| c.is_ascii_digit()) { return named }
    by_kind.into()
}

fn is_html(h: &Head) -> bool {
    let start = String::from_utf8_lossy(&h.first[..h.first.len().min(200)]).trim_start_matches('\u{feff}').trim_start().to_ascii_lowercase();
    h.kind.contains("html") || start.starts_with("<!doctype html") || start.starts_with("<html")
}

fn denied(h: &Head) -> String {
    let page = String::from_utf8_lossy(&h.first).to_lowercase();
    if matches!(h.status, 404 | 410) { "Documentul nu mai există pe Google Drive".into() }
    else if page.contains("quota exceeded") || page.contains("too many users") { "Google limitează acum descărcarea acestui document. Încearcă din nou mâine".into() }
    else if h.url.contains("accounts.google.com") || matches!(h.status, 401 | 403) { "Documentul Google nu e public sau are descărcarea oprită. Deschide linkul în browser, cu contul tău, ori cere-l de la cine ține cursul".into() }
    else if h.status >= 400 { format!("Google a răspuns cu codul {}", h.status) }
    else { "Google arată o pagină în loc de fișier. Deschide linkul în browser".into() }
}

impl Links {
    /// Unde duce linkul. O eroare de rețea contează doar la documentele Google: un link mort rămâne link.
    pub fn look(&self, net: &Net, link: &str, own: &str, cancel: &AtomicBool) -> Result<Found> {
        let Ok(mut u) = Url::parse(link) else { return Ok(Found::Page) };
        for _ in 0..2 { if let Some(i) = inner(&u) { u = i } }
        let (mut url, google) = match target(&u, own) {
            Target::Skip => return Ok(Found::Page),
            Target::Slides(url) => {
                let (status, _, page) = net.request(&url, &[], None, cancel)?;
                return Ok(match slides::read(&page) {
                    _ if status >= 400 && !matches!(status, 404 | 410) => Found::Refused(format!("Google a răspuns cu codul {status}")),
                    Ok(d) => Found::Slides(Box::new(d), url),
                    Err(e) => Found::Refused(format!("{e:#}")),
                });
            }
            Target::Folder(id) => return folder(net, id, cancel),
            Target::Published(url) => {
                let text = site::fragment(&net.get(&url, cancel)?, "#contents");
                return Ok(if text.is_empty() { Found::Refused("Documentul Google publicat nu se mai deschide".into()) } else { Found::Text(text) });
            }
            Target::Get(url) => (url, false),
            Target::Google(url) => (url, true),
        };
        if self.pages.lock().unwrap().contains(&url) { return Ok(Found::Page) }
        let mut h = match net.head(&url, if google { 4 } else { 1 }, cancel) {
            Ok(h) => h,
            Err(e) => { check(cancel)?; if google { return Err(e) } self.pages.lock().unwrap().insert(url); return Ok(Found::Page) }
        };
        // Fișier prea mare pentru verificarea antivirus a Google: „descarcă oricum”, dar mai jos doar documente și video.
        let mut unchecked = false;
        if google && is_html(&h) && url.contains("/uc?") && String::from_utf8_lossy(&h.first).contains("Virus scan warning") {
            url = url.replace("https://drive.google.com/uc?", "https://drive.usercontent.google.com/download?") + "&confirm=t";
            h = net.head(&url, 4, cancel)?;
            unchecked = true;
        }
        // Fișier gol: nu are niciun octet de trimis.
        if h.status == 416 { return Ok(Found::Page) }
        if h.status >= 400 || is_html(&h) {
            if google { return Ok(Found::Refused(denied(&h))) }
            self.pages.lock().unwrap().insert(url);
            return Ok(Found::Page);
        }
        let named = if h.name.is_empty() { let (stem, ext) = from_url(&h.url); if ext.is_empty() { stem } else { format!("{stem}.{ext}") } } else { h.name.clone() };
        let ext = extension(&named, &h);
        let name = match named.rsplit_once('.') { Some((stem, e)) if e.eq_ignore_ascii_case(&ext) => stem.trim().to_string(), _ => named.trim().to_string() };
        if PROGRAMS.contains(&ext.as_str()) { return Ok(Found::Refused(format!("Linkul duce la un program (.{ext}). Din siguranță, am păstrat doar linkul"))) }
        if VIDEO.contains(&ext.as_str()) {
            if google { return Ok(Found::Video { media: Media::Player(u.into()), name }) }
            if VIDEO.contains(&from_url(&url).1.as_str()) { return Ok(Found::Video { media: Media::Direct(url), name }) }
        }
        let known = DOCS.contains(&ext.as_str()) || IMAGES.contains(&ext.as_str()) || VIDEO.contains(&ext.as_str());
        if ext.is_empty() || (unchecked && !known) {
            return Ok(if google { Found::Refused("Nu recunosc tipul fișierului. Deschide linkul în browser".into()) } else { Found::Page });
        }
        Ok(Found::File { url, name: if h.name.is_empty() { String::new() } else { name }, ext })
    }
}

/// Tot ce e într-un folder Google Drive public, cu subfolderele lui.
fn folder(net: &Net, id: String, cancel: &AtomicBool) -> Result<Found> {
    let (mut out, mut queue, mut seen) = (vec![], vec![id.clone()], HashSet::from([id]));
    while let Some(id) = queue.pop() {
        let page = net.get(&format!("https://drive.google.com/embeddedfolderview?id={id}"), cancel)?;
        for (name, href) in entries(&page.html) {
            match Url::parse(&href).map(|u| target(&u, "")) {
                Ok(Target::Folder(id)) => if seen.insert(id.clone()) { queue.push(id) },
                _ => out.push((name, href)),
            }
            if out.len() >= FOLDER_LIMIT { return Ok(Found::Folder(out, false)) }
        }
        if seen.len() > 100 { return Ok(Found::Folder(out, false)) }
    }
    Ok(if out.is_empty() { Found::Refused("Folderul Google Drive e gol sau nu e public".into()) } else { Found::Folder(out, true) })
}

fn entries(html: &str) -> Vec<(String, String)> {
    let doc = Html::parse_document(html);
    let (entry, link, title) = (site::sel(".flip-entry"), site::sel("a[href]"), site::sel(".flip-entry-title"));
    doc.select(&entry).filter_map(|e| Some((e.select(&title).next().map(site::text).unwrap_or_default(), e.select(&link).next()?.attr("href")?.to_string()))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> Target { let mut u = Url::parse(s).unwrap(); for _ in 0..2 { if let Some(i) = inner(&u) { u = i } } target(&u, "scoala.ro") }
    fn head(kind: &str, first: &[u8]) -> Head { Head { status: 200, url: String::new(), kind: kind.into(), name: String::new(), first: first.into() } }

    #[test]
    fn google_links() {
        let uc = |id: &str| Target::Google(format!("https://drive.google.com/uc?export=download&id={id}"));
        for s in ["https://drive.google.com/file/d/1a-B_c/preview", "https://drive.google.com/file/u/0/d/1a-B_c/view?usp=sharing", "https://drive.google.com/open?id=1a-B_c", "https://drive.google.com/uc?export=view&id=1a-B_c", "https://docs.google.com/file/d/1a-B_c/edit"] {
            assert_eq!(at(s), uc("1a-B_c"), "{s}");
        }
        assert_eq!(at("https://drive.google.com/file/d/1a/view?resourcekey=0-x"), Target::Google("https://drive.google.com/uc?export=download&id=1a&resourcekey=0-x".into()));
        assert_eq!(at("https://docs.google.com/document/d/1a/edit?usp=sharing"), Target::Google("https://docs.google.com/document/d/1a/export?format=docx".into()));
        assert_eq!(at("https://docs.google.com/spreadsheets/u/1/d/1a/htmlembed"), Target::Google("https://docs.google.com/spreadsheets/d/1a/export?format=xlsx".into()));
        assert_eq!(at("https://docs.google.com/presentation/d/1a/embed?start=false"), Target::Google("https://docs.google.com/presentation/d/1a/export/pptx?".into()));
        assert_eq!(at("https://docs.google.com/spreadsheets/d/e/2PACX-1/pubhtml?widget=true"), Target::Google("https://docs.google.com/spreadsheets/d/e/2PACX-1/pub?output=xlsx".into()));
        assert_eq!(at("https://docs.google.com/document/d/e/2PACX-1/pub?embedded=true"), Target::Published("https://docs.google.com/document/d/e/2PACX-1/pub".into()));
        assert_eq!(at("https://docs.google.com/presentation/d/e/2PACX-1/embed?start=false&loop=false"), Target::Slides("https://docs.google.com/presentation/d/e/2PACX-1/pub".into()));
        assert_eq!(at("https://drive.google.com/drive/u/0/folders/1a?usp=x"), Target::Folder("1a".into()));
        assert_eq!(at("https://drive.google.com/embeddedfolderview?id=1a#list"), Target::Folder("1a".into()));
        assert_eq!(at("https://docs.google.com/forms/d/e/1F/viewform"), Target::Skip);
        assert_eq!(at("https://drive.google.com/file/d/..%2F/view"), Target::Skip);
    }

    #[test]
    fn viewers_and_the_course_site() {
        let get = |s: &str| Target::Get(s.into());
        assert_eq!(at("https://docs.google.com/gview?url=https%3A%2F%2Fa.ro%2Fx.docx&embedded=true"), get("https://a.ro/x.docx"));
        assert_eq!(at("https://view.officeapps.live.com/op/embed.aspx?src=https%3A%2F%2Fa.ro%2Fx.pptx"), get("https://a.ro/x.pptx"));
        assert_eq!(at("https://a.ro/pdfjs/web/viewer.html?file=%2Fdoc%2Fx.pdf"), get("https://a.ro/doc/x.pdf"));
        assert_eq!(at("https://www.dropbox.com/scl/fi/a/x.pdf?rlkey=k&dl=0"), get("https://www.dropbox.com/scl/fi/a/x.pdf?rlkey=k&dl=1"));
        // Pe platformă nu se deschid linkuri care ar putea fi acțiuni.
        assert_eq!(at("https://scoala.ro/?action=logout"), Target::Skip);
        assert_eq!(at("https://scoala.ro/wp-content/uploads/a"), get("https://scoala.ro/wp-content/uploads/a"));
        assert_eq!(at("https://www.youtube.com/watch?v=abc"), Target::Skip);
    }

    #[test]
    fn file_types() {
        assert_eq!(extension("Anexa nr. 2 .pdf", &head("application/octet-stream", b"%PDF-1.7")), "pdf");
        assert_eq!(extension("4. Draft - Contract de inchiriere", &head("application/octet-stream", b"%PDF-1.4")), "pdf");
        assert_eq!(extension("Pachete 08.12.2025", &head("application/octet-stream", b"PK\x03\x04..word/document.xml")), "docx");
        assert_eq!(extension("plan.dwg", &head("application/octet-stream", b"AC1027")), "dwg");
        assert_eq!(extension("date", &head("application/json", b"{}")), "");
        assert_eq!(extension("joc", &head("application/octet-stream", b"MZ\x90")), "exe");
        assert_eq!(extension("film", &head("", b"\0\0\0\x20ftypisom")), "mp4");
    }

    #[test]
    fn folder_page() {
        let h = r#"<div class="flip-entry"><a href="https://drive.google.com/file/d/1x/view"><div class="flip-entry-title">Plan.pdf</div></a></div>"#;
        assert_eq!(entries(h), vec![("Plan.pdf".to_string(), "https://drive.google.com/file/d/1x/view".to_string())]);
    }
}
