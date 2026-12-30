//! Prezentările Google publicate ca pagină web nu au fișier de descărcat, dar pagina conține toate slide-urile ca SVG.
//! De aici ies un PDF (o pagină pe slide), textul și linkurile. Ce a ascuns autorul nu se ia, iar dacă a oprit descărcarea nu se ia nimic.
use crate::net::{Net, check};
use crate::site::escape;
use anyhow::{Result, anyhow, bail};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use svg2pdf::usvg::{self, ImageKind, roxmltree};

const IMAGE_LIMIT: u64 = 60 << 20;
/// Cât poate avea o porțiune cu efecte (umbre), în pixeli.
const EFFECT_LIMIT: f32 = 16e6;

type Images = HashMap<String, ImageKind>;

pub struct Deck { pub title: String, slides: Vec<Slide>, pub absent: usize }

struct Slide { svg: String, text: Vec<String>, images: Vec<String>, links: Vec<(String, String)>, inner: Vec<String> }

/// Citește un șir JavaScript între apostrofuri, de după primul apostrof. Întoarce și ce urmează după el.
fn js_string(s: &str) -> Option<(String, &str)> {
    let (mut out, mut units, mut at) = (String::with_capacity(s.len().min(1 << 16)), vec![], 0);
    let flush = |units: &mut Vec<u16>, out: &mut String| { out.push_str(&String::from_utf16_lossy(units)); units.clear() };
    loop {
        let stop = at + s[at..].find(['\'', '\\'])?;
        if stop > at { flush(&mut units, &mut out); out.push_str(&s[at..stop]) }
        if s.as_bytes()[stop] == b'\'' { flush(&mut units, &mut out); return Some((out, &s[stop + 1..])) }
        let c = s[stop + 1..].chars().next()?;
        at = stop + 1 + c.len_utf8();
        let digits = match c { 'x' => 2, 'u' => 4, _ => 0 };
        if digits > 0 {
            units.push(u16::from_str_radix(s.get(at..at + digits)?, 16).ok()?);
            at += digits;
            continue;
        }
        flush(&mut units, &mut out);
        match c { 'n' => out.push('\n'), 't' => out.push('\t'), 'r' => out.push('\r'), 'b' | 'f' | 'v' | '0' | '\n' => {} c => out.push(c) }
    }
}

const XLINK: &str = "http://www.w3.org/1999/xlink";

fn slide(svg: String) -> Result<Slide> {
    let mut s = Slide { svg: String::new(), text: vec![], images: vec![], links: vec![], inner: vec![] };
    let doc = roxmltree::Document::parse(&svg)?;
    for n in doc.descendants().filter(|n| n.is_element()) {
        // Textul are mereu rând nou la final; altfel e descrierea unei imagini.
        if let Some(t) = n.attribute("aria-label").filter(|t| t.ends_with('\n') && n.has_tag_name(("http://www.w3.org/2000/svg", "g"))) {
            let t = t.trim();
            if !t.is_empty() { s.text.push(t.into()) }
        }
        let Some(href) = n.attribute((XLINK, "href")).or(n.attribute("href")) else { continue };
        match n.tag_name().name() {
            "image" if href.starts_with("https://") => if !s.images.iter().any(|i| i == href) { s.images.push(href.into()) },
            "a" => if let Some(id) = href.strip_prefix("#slide=id.") { s.inner.push(id.into()) }
                else if let Some(u) = outside(href).filter(|u| !s.links.iter().any(|l| l.1 == *u)) { s.links.push((n.attribute("aria-label").unwrap_or("").trim().into(), u)) },
            _ => {}
        }
    }
    drop(doc);
    s.svg = svg;
    Ok(s)
}

/// Linkurile din slide-uri trec prin google.com/url?q=…
fn outside(href: &str) -> Option<String> {
    let u = url::Url::parse(href).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
    if u.host_str() == Some("www.google.com") && u.path() == "/url" { return u.query_pairs().find(|(k, _)| k == "q").and_then(|(_, v)| outside(&v)) }
    Some(u.into())
}

/// `Err` are mesajul pentru om.
pub fn read(page: &str) -> Result<Deck> {
    let data = page.split_once("var viewerData = {").map(|x| x.1).ok_or_else(|| anyhow!("Prezentarea nu se mai deschide: autorul i-a oprit publicarea"))?;
    let flag = |name: &str| data.split_once(name).is_some_and(|(_, v)| v.trim_start().starts_with("true"));
    if flag("hideExportControls:") { bail!("Autorul a oprit descărcarea prezentării. O poți vedea doar pe platformă") }
    let title = data.split_once("title: '").and_then(|(_, t)| js_string(t)).map(|x| x.0).unwrap_or_default();
    let list = data.split_once("docData:").and_then(|(_, d)| serde_json::Deserializer::from_str(d).into_iter::<serde_json::Value>().next()?.ok()).unwrap_or_default();
    let list: Vec<(String, bool)> = list[1].as_array().into_iter().flatten().filter_map(|s| Some((s[0].as_str()?.to_string(), s[12] == 0))).collect();

    let (mut found, mut rest) = (HashMap::new(), data);
    while let Some((_, after)) = rest.split_once("SK_svgData = '") {
        let Some((svg, after)) = js_string(after) else { break };
        let Some((id, after)) = after.split_once("setPageData('").and_then(|(_, a)| js_string(a)) else { break };
        found.insert(id, slide(svg)?);
        rest = after;
    }
    if found.is_empty() { bail!("Google a schimbat felul în care arată prezentările publicate, așa că nu am găsit slide-urile. Deschide linkul în browser") }

    // Un slide ascuns se vede doar dacă trimite la el un slide care se vede.
    let mut shown: HashSet<String> = list.iter().filter(|s| !s.1).map(|s| s.0.clone()).collect();
    let mut queue: Vec<String> = shown.iter().cloned().collect();
    while let Some(id) = queue.pop() {
        for to in found.get(&id).map(|s| s.inner.as_slice()).unwrap_or_default() { if shown.insert(to.clone()) { queue.push(to.clone()) } }
    }
    let wanted: Vec<String> = list.into_iter().map(|s| s.0).filter(|id| shown.contains(id)).collect();
    let slides: Vec<Slide> = wanted.iter().filter_map(|id| found.remove(id)).collect();
    if slides.is_empty() { bail!("Prezentarea nu are niciun slide vizibil") }
    Ok(Deck { title: title.trim().into(), absent: wanted.len() - slides.len(), slides })
}

impl Deck {
    /// Textul slide-urilor, pentru pagina lecției: în PDF e desenat, deci nu se poate căuta sau copia.
    pub fn html(&self) -> String {
        if self.slides.iter().all(|s| s.text.is_empty()) { return String::new() }
        let mut h = String::from("<h2>Textul prezentării</h2>");
        for (i, s) in self.slides.iter().enumerate().filter(|(_, s)| !s.text.is_empty()) {
            h.push_str(&format!("<h3>Slide {}</h3>", i + 1));
            for t in &s.text { h.push_str(&format!("<p>{}</p>", t.lines().map(str::trim).filter(|l| !l.is_empty()).map(escape).collect::<Vec<_>>().join("<br>"))) }
        }
        h
    }

    pub fn links(&self) -> Vec<(String, String)> {
        let mut seen = HashSet::new();
        self.slides.iter().flat_map(|s| &s.links).filter(|l| seen.insert(&l.1)).cloned().collect()
    }

    /// Scrie PDF-ul. Întoarce câte imagini nu s-au putut lua.
    pub fn save(&self, net: &Net, dest: &Path, cancel: &AtomicBool) -> Result<usize> {
        let (images, lost) = self.images(net, cancel)?;
        // Bibliotecile de desen pot ceda la un slide ciudat; restul descărcării merge mai departe.
        let pdf = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.pdf(images, cancel))).unwrap_or_else(|_| Err(anyhow!("prezentarea are un slide care nu se poate desena. Deschide linkul în browser")))?;
        let part = crate::names::with_suffix(dest, ".part");
        std::fs::write(&part, pdf)?;
        std::fs::rename(&part, dest)?;
        Ok(lost)
    }

    fn images(&self, net: &Net, cancel: &AtomicBool) -> Result<(Images, usize)> {
        let mut urls: Vec<&String> = self.slides.iter().flat_map(|s| &s.images).collect();
        urls.sort();
        urls.dedup();
        let (next, done, lost) = (AtomicUsize::new(0), Mutex::new(HashMap::new()), AtomicUsize::new(0));
        std::thread::scope(|t| for _ in 0..6.min(urls.len()) {
            t.spawn(|| while let Some(u) = urls.get(next.fetch_add(1, Ordering::Relaxed)) {
                if check(cancel).is_err() { return }
                match (0..3).find_map(|i| { if i > 0 { crate::net::pause(cancel, 1500).ok()? } net.bytes(u, IMAGE_LIMIT).ok() }).and_then(|(b, _)| image(b)) {
                    Some(k) => { done.lock().unwrap().insert(u.to_string(), k); }
                    None => { lost.fetch_add(1, Ordering::Relaxed); }
                }
            });
        });
        check(cancel)?;
        Ok((done.into_inner().unwrap(), lost.into_inner()))
    }

    fn pdf(&self, images: Images, cancel: &AtomicBool) -> Result<Vec<u8>> {
        let (images, mut book) = (Arc::new(images), Book::default());
        for s in &self.slides {
            check(cancel)?;
            let (svg, changed) = simpler(&s.svg, &images)?;
            let tree = usvg::Tree::from_str(&svg, &options(images.clone(), changed))?;
            let raster_scale = (EFFECT_LIMIT / effects(tree.root()).max(1.0)).sqrt().min(2.0);
            let (chunk, drawing) = svg2pdf::to_chunk(&tree, svg2pdf::ConversionOptions { raster_scale, ..Default::default() }).map_err(|e| anyhow!("slide de nedesenat: {e}"))?;
            // Slide-ul are 96 de puncte pe inch, PDF-ul 72.
            book.page(chunk.as_bytes(), drawing.get(), tree.size().width() * 0.75, tree.size().height() * 0.75).ok_or_else(|| anyhow!("slide de nedesenat"))?;
        }
        Ok(book.finish(&self.title))
    }
}

/// Un PDF în care ce se repetă pe slide-uri (fundal, siglă) stă o singură dată.
#[derive(Default)]
struct Book { out: Vec<u8>, offsets: Vec<usize>, same: HashMap<[u8; 32], usize>, pages: Vec<usize> }

/// Primele obiecte: cuprinsul, lista de pagini și titlul.
const RESERVED: usize = 3;

impl Book {
    fn put(&mut self, id: usize, body: &[&[u8]]) {
        if self.out.is_empty() { self.out.extend(b"%PDF-1.7\n%\x80\x80\x80\x80\n") }
        if self.offsets.len() < id { self.offsets.resize(id, 0) }
        self.offsets[id - 1] = self.out.len();
        self.out.extend(format!("{id} 0 obj\n").as_bytes());
        for b in body { self.out.extend(*b) }
        self.out.extend(b"\nendobj\n");
    }

    fn add(&mut self, body: &[&[u8]]) -> usize {
        let id = self.offsets.len().max(RESERVED) + 1;
        self.put(id, body);
        id
    }

    /// Adaugă un slide: obiectele lui, de la cele fără legături spre cele care le folosesc.
    fn page(&mut self, chunk: &[u8], drawing: i32, w: f32, h: f32) -> Option<()> {
        let link = regex::bytes::Regex::new(r"\b(\d+) 0 R\b").unwrap();
        let number = |b: &[u8]| std::str::from_utf8(b).ok()?.parse::<i32>().ok();
        let (mut waiting, mut known) = (objects(chunk)?, HashMap::<i32, usize>::new());
        while !waiting.is_empty() {
            let before = waiting.len();
            let mut later = vec![];
            for (old, dict, stream) in waiting {
                if !link.captures_iter(dict).all(|c| number(&c[1]).is_some_and(|n| known.contains_key(&n))) { later.push((old, dict, stream)); continue }
                let dict = link.replace_all(dict, |c: &regex::bytes::Captures| format!("{} 0 R", known[&number(&c[1]).unwrap()]).into_bytes());
                let key: [u8; 32] = Sha256::new().chain_update(&dict).chain_update(stream).finalize().into();
                let id = match self.same.get(&key) { Some(id) => *id, None => { let id = self.add(&[&dict, stream]); self.same.insert(key, id); id } };
                known.insert(old, id);
            }
            if later.len() == before { return None }
            waiting = later;
        }
        let draw = format!("{w} 0 0 {h} 0 0 cm /S Do");
        let content = self.add(&[format!("<< /Length {} >>\nstream\n{draw}\nendstream", draw.len()).as_bytes()]);
        let page = self.add(&[format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents {content} 0 R /Resources << /XObject << /S {} 0 R >> >> >>", known.get(&drawing)?).as_bytes()]);
        self.pages.push(page);
        Some(())
    }

    fn finish(mut self, title: &str) -> Vec<u8> {
        let kids: String = self.pages.iter().map(|p| format!("{p} 0 R ")).collect();
        let title: String = title.encode_utf16().map(|u| format!("{u:04X}")).collect();
        self.put(1, &[b"<< /Type /Catalog /Pages 2 0 R /ViewerPreferences << /DisplayDocTitle true >> >>"]);
        self.put(2, &[format!("<< /Type /Pages /Count {} /Kids [{kids}] >>", self.pages.len()).as_bytes()]);
        self.put(3, &[format!("<< /Title <FEFF{title}> >>").as_bytes()]);
        let (start, size) = (self.out.len(), self.offsets.len() + 1);
        self.out.extend(format!("xref\n0 {size}\n0000000000 65535 f\r\n").as_bytes());
        for o in &self.offsets { self.out.extend(format!("{o:010} 00000 n\r\n").as_bytes()) }
        self.out.extend(format!("trailer\n<< /Size {size} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{start}\n%%EOF\n").as_bytes());
        self.out
    }
}

type Object<'a> = (i32, &'a [u8], &'a [u8]);

/// Desparte obiectele scrise de biblioteca PDF: (număr, descriere, conținut).
fn objects(mut b: &[u8]) -> Option<Vec<Object<'_>>> {
    let find = |b: &[u8], what: &[u8]| b.windows(what.len()).position(|w| w == what);
    let mut out = vec![];
    while !b.trim_ascii_start().is_empty() {
        b = b.trim_ascii_start();
        let head = find(b, b" 0 obj\n")?;
        let id = std::str::from_utf8(&b[..head]).ok()?.parse().ok()?;
        b = &b[head + 7..];
        let (end, stream) = (find(b, b"\nendobj\n")?, find(b, b"\nstream\n"));
        let (dict, body) = match stream.filter(|s| *s < end) {
            None => (&b[..end], &b[end..end]),
            Some(s) => {
                let at = find(&b[..s], b"/Length ")? + 8;
                let digits = b[at..].iter().take_while(|c| c.is_ascii_digit()).count();
                let length: usize = std::str::from_utf8(&b[at..at + digits]).ok()?.parse().ok()?;
                let end = s + 8 + length + "\nendstream".len();
                if b.get(end..end + 8)? != b"\nendobj\n" { return None }
                (&b[..s], &b[s..end])
            }
        };
        out.push((id, dict, body));
        b = &b[dict.len() + body.len() + 8..];
    }
    Some(out)
}

/// Doar imaginile descărcate: SVG-ul nu are voie să citească fișiere de pe calculator.
fn options(images: Arc<Images>, changed: Images) -> usvg::Options<'static> {
    let mut o = usvg::Options::default();
    o.image_href_resolver.resolve_data = Box::new(|_, _, _| None);
    o.image_href_resolver.resolve_string = Box::new(move |href, _| changed.get(href).or_else(|| images.get(href)).cloned());
    o
}

/// Cea mai mare suprafață cu efecte din slide.
fn effects(g: &usvg::Group) -> f32 {
    let own = if g.filters().is_empty() { 0.0 } else { g.layer_bounding_box().transform(g.transform()).map_or(f32::MAX, |b| b.width() * b.height()) };
    g.children().iter().filter_map(|n| if let usvg::Node::Group(g) = n { Some(effects(g)) } else { None }).fold(own, f32::max)
}

/// Unde stă fiecare formă cu umbră: (stânga, sus, dreapta, jos).
fn shapes(g: &usvg::Group, out: &mut HashMap<String, [f32; 4]>) {
    let b = g.bounding_box();
    for f in g.filters() { out.insert(f.id().into(), [b.left(), b.top(), b.right(), b.bottom()]); }
    for n in g.children() { if let usvg::Node::Group(g) = n { shapes(g, out) } }
}

/// Aplică din timp filtrele de culoare pe imagini, la mărimea lor reală, și dă umbrelor doar zona de care au nevoie.
/// Lăsate așa, biblioteca PDF le-ar desena la mărimi uriașe.
fn simpler(svg: &str, images: &Arc<Images>) -> Result<(String, Images)> {
    let doc = roxmltree::Document::parse(svg)?;
    let (mut edits, mut changed) = (vec![], Images::new());
    let sides: Vec<f32> = doc.root_element().attribute("viewBox").unwrap_or("0 0 960 540").split_whitespace().filter_map(|n| n.parse().ok()).collect();
    let mut zones = HashMap::new();
    if svg.contains("\"userSpaceOnUse\"") { shapes(usvg::Tree::from_str(svg, &options(Default::default(), Images::new()))?.root(), &mut zones) }
    for n in doc.descendants() {
        if n.tag_name().name() == "filter" && n.attribute("filterUnits") == Some("userSpaceOnUse") && n.attribute("width").is_none() && let [x, y, w, h] = sides[..] {
            let blur = n.children().filter_map(|c| c.attribute("stdDeviation")?.split_whitespace().next()?.parse::<f32>().ok()).fold(0.0, f32::max) * 3.0 + 2.0;
            let z = zones.get(n.attribute("id").unwrap_or("")).copied().unwrap_or([x, y, x + w, y + h]);
            let (left, top) = ((z[0] - blur).max(x), (z[1] - blur).max(y));
            let (wide, tall) = (((z[2] + blur).min(x + w) - left).max(1.0), ((z[3] + blur).min(y + h) - top).max(1.0));
            let at = n.range().start + "<filter".len();
            edits.push((at..at, format!(r#" x="{left}" y="{top}" width="{wide}" height="{tall}""#)));
        }
        let (true, Some(filter), Some(href)) = (n.has_tag_name(("http://www.w3.org/2000/svg", "image")), n.attribute_node("filter"), n.attribute_node((XLINK, "href"))) else { continue };
        let id = filter.value().trim_start_matches("url(#").trim_end_matches(')');
        let Some(f) = doc.descendants().find(|d| d.tag_name().name() == "filter" && d.attribute("id") == Some(id)) else { continue };
        let Some(done) = filtered(&svg[f.range()], filter.value(), n.attribute("width"), n.attribute("height"), href.value(), images) else { continue };
        let name = format!("efect-{}", changed.len());
        edits.push((filter.range(), String::new()));
        edits.push((href.range_value(), name.clone()));
        changed.insert(name, done);
    }
    edits.sort_by_key(|e| e.0.start);
    let mut out = svg.to_string();
    for (range, text) in edits.into_iter().rev() { out.replace_range(range, &text) }
    Ok((out, changed))
}

fn filtered(filter: &str, name: &str, w: Option<&str>, h: Option<&str>, href: &str, images: &Arc<Images>) -> Option<ImageKind> {
    let (ImageKind::JPEG(b) | ImageKind::PNG(b) | ImageKind::GIF(b) | ImageKind::WEBP(b)) = images.get(href)? else { return None };
    let (pw, ph) = image::ImageReader::new(std::io::Cursor::new(&b[..])).with_guessed_format().ok()?.into_dimensions().ok()?;
    let small = (2400.0 / pw.max(ph) as f32).min(1.0);
    let (pw, ph) = (((pw as f32 * small) as u32).max(1), ((ph as f32 * small) as u32).max(1));
    let (w, h) = (w?.parse::<f32>().ok()?, h?.parse::<f32>().ok()?);
    let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{pw}" height="{ph}" viewBox="0 0 {w} {h}" preserveAspectRatio="none"><defs>{filter}</defs><image filter="{name}" width="{w}" height="{h}" preserveAspectRatio="none" xlink:href="{}"/></svg>"#, escape(href));
    let tree = usvg::Tree::from_str(&svg, &options(images.clone(), Images::new())).ok()?;
    let mut map = resvg::tiny_skia::Pixmap::new(pw, ph)?;
    resvg::render(&tree, Default::default(), &mut map.as_mut());
    image(map.encode_png().ok()?)
}

/// O imagine stricată ar opri tot slide-ul, așa că se verifică înainte.
fn image(b: Vec<u8>) -> Option<ImageKind> {
    let format = image::guess_format(&b).ok()?;
    let shown = image::load_from_memory_with_format(&b, format).ok()?;
    // În PDF un PNG se comprimă slab: pozele fără transparență trec în JPEG dacă ies mult mai mici.
    if format != image::ImageFormat::Jpeg && b.len() > 200 << 10 {
        let whole = !shown.color().has_alpha() || shown.to_rgba8().pixels().all(|p| p.0[3] == 255);
        let mut jpeg = vec![];
        if whole && image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90).encode_image(&shown.to_rgb8()).is_ok() && jpeg.len() < b.len() / 2 { return Some(ImageKind::JPEG(Arc::new(jpeg))) }
    }
    let b = Arc::new(b);
    match format {
        image::ImageFormat::Jpeg => Some(ImageKind::JPEG(b)),
        image::ImageFormat::Png => Some(ImageKind::PNG(b)),
        image::ImageFormat::Gif => Some(ImageKind::GIF(b)),
        image::ImageFormat::WebP => Some(ImageKind::WEBP(b)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(hide: bool) -> String {
        let svg = |id: &str, inside: &str| format!(r#"SK_svgData = '\x3csvg viewBox\x3d\x220 0 960 540\x22 width\x3d\x22960\x22 height\x3d\x22540\x22 xmlns\x3d\x22http:\/\/www.w3.org\/2000\/svg\x22 xmlns:xlink\x3d\x22http:\/\/www.w3.org\/1999\/xlink\x22\x3e{inside}\x3c\/svg\x3e'; SK_viewerApp.setPageData('{id}', SK_svgData, []);"#);
        let text = r"\x3cg aria-label\x3d\x22P\u00e2lnia v\xe2nz\u0103rii \ud83d\ude00\x26#xa;Pasul 1\x26#xa;\x22\x3e\x3cpath d\x3d\x22M0 0L9 9L0 9z\x22 fill\x3d\x22#f00\x22\/\x3e\x3c\/g\x3e\x3cg aria-label\x3d\x22poza.jpg\x22\/\x3e";
        let links = r"\x3ca xlink:href\x3d\x22https:\/\/www.google.com\/url?q\x3dhttps:\/\/a.ro\/x.pdf\x26amp;sa\x3dD\x22\/\x3e\x3ca xlink:href\x3d\x22#slide\x3did.c\x22\/\x3e";
        format!("<script>var viewerData = {{title: 'It\\x27s', docData: [[365760,205740],[[\"a\",0,\"\",[],[],[],[],[],[],\"\",[],[],1],[\"b\",1,\"\",[],[],[],[],[],[],\"\",[],[],0],[\"c\",2,\"\",[],[],[],[],[],[],\"\",[],[],0]]], hideExportControls:  {hide} }};</script>{}{}{}", svg("a", &format!("{text}{links}")), svg("b", ""), svg("c", ""))
    }

    #[test]
    fn published_slides() {
        let d = read(&page(false)).unwrap();
        assert_eq!((d.title.as_str(), d.slides.len(), d.absent), ("It's", 2, 0));
        assert_eq!(d.slides[0].text, vec!["Pâlnia vânzării 😀\nPasul 1"]);
        assert_eq!(d.links(), vec![(String::new(), "https://a.ro/x.pdf".to_string())]);
        assert!(d.html().contains("<h3>Slide 1</h3><p>Pâlnia vânzării 😀<br>Pasul 1</p>"));
        let pdf = d.pdf(HashMap::new(), &AtomicBool::new(false)).unwrap();
        assert!(pdf.starts_with(b"%PDF") && pdf.windows(8).any(|w| w == b"/Count 2"));
        assert!(d.slides.len() == 2 && pdf.ends_with(b"%%EOF\n"));
    }

    #[test]
    fn repeated_objects_are_kept_once() {
        let chunk = |a: i32, b: i32| format!("{a} 0 obj\n<<\n  /Length 21\n  /SMask {b} 0 R\n>>\nstream\nx 9 0 R\nendobj\n\nstream\nendstream\nendobj\n\n{b} 0 obj\n<< /A 1 >>\nendobj\n\n");
        let chunk = |a, b| chunk(a, b).replace("/Length 21", "/Length 22");
        let mut book = Book::default();
        book.page(chunk(1, 2).as_bytes(), 1, 720.0, 405.0).unwrap();
        book.page(chunk(7, 5).as_bytes(), 7, 720.0, 405.0).unwrap();
        // 3 rezervate, masca, desenul, câte un conținut și o pagină pentru fiecare slide.
        assert_eq!((book.offsets.len(), book.pages.len()), (9, 2));
        let pdf = String::from_utf8_lossy(&book.finish("Ș")).into_owned();
        assert!(pdf.contains("/SMask 4 0 R") && pdf.contains("x 9 0 R") && pdf.contains("<FEFF0218>") && pdf.contains("/S 5 0 R"));
    }

    #[test]
    fn effects_stay_small() {
        let mut png = std::io::Cursor::new(vec![]);
        image::RgbImage::from_pixel(8, 4, image::Rgb([200, 0, 0])).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let images = Arc::new(Images::from([("https://a.ro/p?a=1&b".to_string(), image(png.into_inner()).unwrap())]));
        let svg = r##"<svg viewBox="0 0 960 540" xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><g filter="url(#s)"><use xlink:href="#p"/></g>
            <defs><filter id="s" filterUnits="userSpaceOnUse"><feGaussianBlur in="SourceAlpha" stdDeviation="9"/></filter></defs><g id="p"><path d="M10 10h50v50z"/></g>
            <defs><filter id="f" filterUnits="objectBoundingBox" x="0%" y="0%" width="100%" height="100%"><feColorMatrix type="matrix" values="0 0 0 0 0 1 0 0 0 0 0 0 1 0 0 0 0 0 1 0" color-interpolation-filters="sRGB"/></filter></defs>
            <g transform="scale(0.01)"><image filter="url(#f)" width="60000" height="30000" preserveAspectRatio="none" xlink:href="https://a.ro/p?a=1&amp;b"/></g></svg>"##;
        let (new, changed) = simpler(svg, &images).unwrap();
        let ImageKind::PNG(b) = &changed["efect-0"] else { panic!() };
        let p = image::load_from_memory(b).unwrap().to_rgb8();
        assert_eq!((p.dimensions(), p.get_pixel(3, 2).0), ((8, 4), [0, 200, 0]));
        let tree = usvg::Tree::from_str(&new, &options(images, changed)).unwrap();
        let area = effects(tree.root());
        assert!(area > 50.0 * 50.0 && area < 120.0 * 120.0, "{area}");
    }

    #[test]
    fn the_author_decides() {
        assert!(read(&page(true)).err().unwrap().to_string().contains("oprit descărcarea"));
        assert!(read("<html>Not found</html>").err().unwrap().to_string().contains("oprit publicarea"));
    }
}
