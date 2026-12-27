//! Fișierele pe care le vede omul: pagina lecției și transcrierea.
use crate::net::Net;
use crate::site::{Content, escape};
use crate::transcribe::Segment;
use anyhow::{Context, Result};
use base64::Engine;
use std::fs;
use std::path::Path;

const STYLE: &str = "body{font:17px/1.6 'Segoe UI',system-ui,sans-serif;max-width:46rem;margin:2rem auto;padding:0 1.2rem;color:#1c1c1c;background:#fff}h1{line-height:1.25;margin:.2rem 0 1rem}\
img,video{max-width:100%;height:auto}.unde{color:#666;font-size:.95rem}table{border-collapse:collapse}td,th{border:1px solid #ccc;padding:.3rem .6rem}a{color:#0a58ca;overflow-wrap:anywhere}section{border-top:1px solid #ddd;margin-top:2rem}\
@media(prefers-color-scheme:dark){body{background:#181818;color:#e8e8e8}a{color:#8ab4f8}.unde{color:#aaa}td,th,section{border-color:#444}}";

fn write(path: &Path, text: &str) -> Result<()> {
    let tmp = crate::names::with_suffix(path, ".part");
    fs::write(&tmp, text).and_then(|_| fs::rename(&tmp, path)).with_context(|| format!("Nu pot scrie {}. Verifică spațiul liber", path.display()))
}

fn local(name: &str) -> String {
    name.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Pune imaginile în pagină, ca să se vadă și fără internet.
fn embed_images(net: &Net, body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(i) = rest.find("<img src=\"") {
        let from = i + 10;
        let Some(len) = rest[from..].find('"') else { break };
        let raw = &rest[from..from + len];
        out.push_str(&rest[..from]);
        match net.bytes(&raw.replace("&amp;", "&").replace("&quot;", "\""), 20 << 20) {
            Ok((data, kind)) if kind.starts_with("image/") => {
                let kind = kind.split(';').next().unwrap_or("image/png");
                out.push_str(&format!("data:{};base64,{}", escape(kind), base64::engine::general_purpose::STANDARD.encode(data)));
            }
            _ => out.push_str(raw),
        }
        rest = &rest[from + len..];
    }
    out + rest
}

pub struct Lesson<'a> { pub title: &'a str, pub place: &'a str, pub url: &'a str, pub note: Option<&'a str> }

/// `media`: (numele fișierului video, numele transcrierii, adresa originală).
pub fn lesson(net: &Net, path: &Path, l: &Lesson, c: &Content, media: &[(String, String, String)], files: &[(String, String)]) -> Result<()> {
    let mut h = format!("<!doctype html><html lang=\"ro\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>{t}</title><style>{STYLE}</style><p class=\"unde\">{p}</p><h1>{t}</h1>",
        t = escape(l.title), p = escape(l.place));
    if let Some(n) = l.note { h.push_str(&format!("<p><strong>{}</strong></p>", escape(n))) }
    for (video, text, _) in media {
        h.push_str(&format!("<p><video controls preload=\"metadata\" src=\"{v}\"></video><br><a href=\"{v}\">Deschide video</a> · <a href=\"{t}\">Transcriere</a></p>", v = local(video), t = local(text)));
    }
    h.push_str(&embed_images(net, &c.body));
    let list = |h: &mut String, title: &str, items: Vec<(String, String)>| if !items.is_empty() {
        h.push_str(&format!("<section><h2>{title}</h2><ul>"));
        for (name, href) in items { h.push_str(&format!("<li><a href=\"{}\">{}</a></li>", escape(&href), escape(if name.is_empty() { &href } else { &name }))) }
        h.push_str("</ul></section>");
    };
    list(&mut h, "Fișiere", files.iter().map(|(n, f)| (n.clone(), local(f))).collect());
    let mut links: Vec<_> = c.links.iter().map(|(n, u)| (if n.is_empty() { u.clone() } else { format!("{n} ({u})") }, u.clone())).collect();
    links.extend(media.iter().filter(|m| !m.2.is_empty()).map(|m| ("Video original".to_string(), m.2.clone())));
    if !l.url.is_empty() { links.push(("Lecția pe platformă".into(), l.url.into())) }
    list(&mut h, "Linkuri", links);
    h.push_str("</html>");
    write(path, &h)
}

fn clock(t: f32) -> String {
    let s = t.max(0.0) as u32;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{:02}:{:02}", s / 60, s % 60) }
}

/// Paragrafe cu minutul la început: se rupe la pauze sau la sfârșit de propoziție, după câteva rânduri.
pub fn paragraphs(segments: &[Segment]) -> Vec<(f32, String)> {
    let mut out: Vec<(f32, String)> = vec![];
    let mut end = f32::MIN;
    for s in segments {
        let new = match out.last() {
            None => true,
            Some((_, p)) => s.t0 - end > 2.5 || p.len() > 1200 || (p.len() > 450 && p.ends_with(['.', '!', '?', '…'])),
        };
        if new { out.push((s.t0, s.text.clone())) } else { let p = &mut out.last_mut().unwrap().1; p.push(' '); p.push_str(&s.text) }
        end = s.t1;
    }
    out
}

pub fn transcript(path: &Path, title: &str, place: &str, segments: &[Segment]) -> Result<()> {
    let mut t = format!("\u{feff}{title}\n{place}\nTranscriere automată: poate conține greșeli, mai ales la nume și cifre.\n");
    if segments.is_empty() { t.push_str("\nNu am găsit vorbire în acest video.\n") }
    for (at, p) in paragraphs(segments) { t.push_str(&format!("\n[{}] {p}\n", clock(at))) }
    write(path, &t.replace('\n', "\r\n"))
}

pub fn problems(path: &Path, list: &[String]) -> Result<()> {
    if list.is_empty() { let _ = fs::remove_file(path); return Ok(()) }
    write(path, &format!("\u{feff}Ce nu s-a putut salva. Pornește din nou descărcarea ca să reîncerci.\r\n\r\n{}\r\n", list.join("\r\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(t0: f32, t1: f32, text: &str) -> Segment { Segment { t0, t1, text: text.into() } }

    #[test]
    fn transcript_paragraphs() {
        let long = format!("{}.", "a".repeat(460));
        let p = paragraphs(&[s(0.0, 2.0, "Bună."), s(2.1, 4.0, &long), s(4.0, 5.0, "Mai departe"), s(9.0, 10.0, "după pauză")]);
        assert_eq!(p.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0.0, 4.0, 9.0]);
        assert_eq!(clock(59.9), "00:59");
        assert_eq!(clock(3725.0), "1:02:05");
    }

    #[test]
    fn local_links() { assert_eq!(local("01 - Ș.mp4"), "01%20-%20%C8%98.mp4"); }
}
