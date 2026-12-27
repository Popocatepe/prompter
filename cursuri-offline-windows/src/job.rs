//! Fluxul complet: citește cursurile, salvează lecțiile, descarcă trei video-uri în paralel și transcrie pe măsură ce vin.
use crate::names::{clean, from_url, numbered, with_suffix};
use crate::net::{check, pause};
use crate::save;
use crate::site::{Content, Course, Item, Kind, Media, Module, Site, parse_content};
use crate::tools::{Quality, Tools, audio_codec, extract_audio};
use crate::transcribe::Transcriber;
use anyhow::{Result, bail};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

const DOWNLOADS: usize = 3;

#[derive(Clone, Debug)]
pub struct Options { pub folder: PathBuf, pub quality: Quality, pub language: String }

#[derive(Clone, Debug, PartialEq)]
pub enum State { Waiting, Working(String, f32), Done(String), Problem(String) }

#[derive(Debug)]
pub enum Event {
    Status(String, f32),
    Row { place: String, title: String },
    State(usize, State),
    Engine(String),
    Finished { problems: usize, stopped: bool, error: Option<String> },
}

struct Row { course: usize, name: String, left: AtomicUsize, problems: Mutex<Vec<String>>, notes: Mutex<Vec<String>> }

struct Clip { row: usize, media: Media, referer: String, base: PathBuf, title: String, place: String }
struct Sound { row: usize, file: PathBuf, text: PathBuf, title: String, place: String }

struct Shared<'a> { site: &'a Site, tools: &'a Tools, cancel: &'a AtomicBool, events: Sender<Event>, rows: Vec<Row> }

impl Shared<'_> {
    fn send(&self, e: Event) { let _ = self.events.send(e); }
    fn working(&self, row: usize, what: &str, p: f32) { self.send(Event::State(row, State::Working(what.into(), p))) }
    fn note(&self, row: usize, n: &str) { self.rows[row].notes.lock().unwrap().push(n.into()) }
    fn problem(&self, row: usize, p: String) { if check(self.cancel).is_ok() { self.rows[row].problems.lock().unwrap().push(p) } }
    /// O parte a lecției e gata; la ultima, lecția primește starea finală.
    fn finish(&self, row: usize) {
        let r = &self.rows[row];
        if r.left.fetch_sub(1, Ordering::AcqRel) != 1 { return }
        let problems = r.problems.lock().unwrap();
        self.send(Event::State(row, if !problems.is_empty() { State::Problem(problems.join(" · ")) }
            else if check(self.cancel).is_err() { State::Waiting }
            else { State::Done(r.notes.lock().unwrap().join(" · ")) }));
    }
}

const LOCKED: &str = "Lecția nu e deschisă pentru contul tău. Când se deschide, pornește din nou descărcarea";

struct Plan { row: usize, item: Item, dir: PathBuf, stem: String, place: String }

pub fn run(site: &Site, courses: &[Course], opt: &Options, cancel: &AtomicBool, events: Sender<Event>) {
    let _awake = Awake::new();
    let result = work(site, courses, opt, cancel, &events);
    let stopped = check(cancel).is_err();
    let (problems, error) = match result { Ok(n) => (n, None), Err(e) => (0, (!stopped).then(|| format!("{e:#}"))) };
    let _ = events.send(Event::Finished { problems, stopped, error });
}

fn work(site: &Site, courses: &[Course], opt: &Options, cancel: &AtomicBool, events: &Sender<Event>) -> Result<usize> {
    let status = { let e = Mutex::new(events.clone()); move |s: &str, p: f32| { let _ = e.lock().unwrap().send(Event::Status(s.into(), p)); } };
    fs::create_dir_all(&opt.folder).map_err(|e| anyhow::anyhow!("Nu pot folosi folderul ales: {e}"))?;
    let tools = Tools::prepare(&site.net, opt.quality, cancel, &status)?;

    let (mut plans, mut rows, mut course_problems): (Vec<Plan>, Vec<Row>, Vec<Vec<String>>) = (vec![], vec![], vec![]);
    let course_dirs = unique(courses.iter().map(|c| clean(&c.title, 45)).collect());
    for (ci, course) in courses.iter().enumerate() {
        status(&format!("Citesc modulele: {}", course.title), 0.0);
        let dir = opt.folder.join(&course_dirs[ci]);
        let mut missing = vec![];
        match site.outline(course, cancel) {
            Ok(o) => {
                let title = &course.title;
                fs::create_dir_all(&dir)?;
                for (name, url) in &o.extra { if let Err(e) = about(site, &dir, name, url, title, cancel) { check(cancel)?; missing.push(format!("{name}: {e:#}")) } }
                for (mi, m) in o.modules.iter().enumerate() { module(&dir, title, ci, mi, o.modules.len(), m, site, &mut plans, &mut rows)?; }
            }
            Err(e) => { check(cancel)?; missing.push(format!("{}: {e:#}", course.title)) }
        }
        course_problems.push(missing);
    }
    for p in &plans { let _ = events.send(Event::Row { place: p.place.clone(), title: p.item.title.clone() }); }
    status("", 0.0);
    if plans.is_empty() { bail!("Nu am găsit lecții. {}", course_problems.concat().join(" · ")) }

    let shared = Shared { site, tools: &tools, cancel, events: events.clone(), rows };
    let (clips_in, clips) = channel::<Clip>();
    let (sound_in, sounds) = channel::<Sound>();
    let clips = Arc::new(Mutex::new(clips));
    std::thread::scope(|t| {
        let shared = &shared;
        for _ in 0..DOWNLOADS {
            let (clips, sound_in) = (clips.clone(), sound_in.clone());
            t.spawn(move || loop {
                let Ok(clip) = clips.lock().unwrap().recv() else { break };
                fetch(shared, clip, &sound_in);
            });
        }
        drop(sound_in);
        let mut whisper = Transcriber::new(&tools, &opt.language);
        t.spawn(move || transcribe_all(shared, &mut whisper, sounds));
        for p in &plans {
            if check(cancel).is_err() { shared.finish(p.row); continue }
            shared.working(p.row, "Citesc lecția", 0.0);
            if let Err(e) = lesson(shared, p, &clips_in) { shared.problem(p.row, format!("{e:#}")) }
            shared.finish(p.row);
            let _ = pause(cancel, 300);
        }
        drop(clips_in);
    });

    let mut total = 0;
    for (ci, mut list) in course_problems.into_iter().enumerate() {
        for r in shared.rows.iter().filter(|r| r.course == ci) { list.extend(r.problems.lock().unwrap().iter().map(|p| format!("{}: {p}", r.name))) }
        total += list.len();
        let dir = opt.folder.join(&course_dirs[ci]);
        if check(cancel).is_ok() && dir.is_dir() { save::problems(&dir.join("00 - Probleme.txt"), &list)? }
    }
    Ok(total)
}

/// Două cursuri sau module cu același nume nu ajung în același folder.
fn unique(names: Vec<String>) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    names.into_iter().map(|n| { let k = seen.entry(n.to_lowercase()).or_insert(0); *k += 1; if *k > 1 { format!("{n} ({k})") } else { n } }).collect()
}

fn about(site: &Site, dir: &Path, name: &str, url: &str, place: &str, cancel: &AtomicBool) -> Result<()> {
    let page = site.open(url, cancel)?;
    let Some(mut c) = parse_content(&page, Kind::Other) else { return Ok(()) };
    if c.body.is_empty() { return Ok(()) }
    c.links.extend(c.media.drain(..).map(|m| ("Video".to_string(), m.url().to_string())));
    let files = attachments(site, dir, "00", &c.files, cancel, &mut |_| {})?;
    save::lesson(&site.net, &dir.join(format!("00 - {name}.html")), &save::Lesson { title: name, place, url, note: None }, &c, &[], &files)
}

#[allow(clippy::too_many_arguments)]
fn module(dir: &Path, course: &str, ci: usize, mi: usize, count: usize, m: &Module, site: &Site, plans: &mut Vec<Plan>, rows: &mut Vec<Row>) -> Result<()> {
    if m.items.is_empty() { return Ok(()) }
    let folder = numbered(mi + 1, count, &m.title, 50);
    let mdir = dir.join(&folder);
    fs::create_dir_all(&mdir)?;
    let place = format!("{course} › {}", m.title);
    if !m.summary.is_empty() {
        let c = Content { body: format!("<p>{}</p>", crate::site::escape(&m.summary)), ..Default::default() };
        save::lesson(&site.net, &mdir.join("00 - Despre modul.html"), &save::Lesson { title: &m.title, place: course, url: &m.items[0].url, note: None }, &c, &[], &[])?;
    }
    for (i, item) in m.items.iter().enumerate() {
        plans.push(Plan { row: rows.len(), item: item.clone(), dir: mdir.clone(), stem: numbered(i + 1, m.items.len(), &item.title, 60), place: place.clone() });
        rows.push(Row { course: ci, name: format!("{folder} / {}", item.title), left: AtomicUsize::new(1), problems: Mutex::default(), notes: Mutex::default() });
    }
    Ok(())
}

fn attachments(site: &Site, dir: &Path, number: &str, files: &[(String, String)], cancel: &AtomicBool, problem: &mut dyn FnMut(String)) -> Result<Vec<(String, String)>> {
    let mut names = vec![];
    for (title, url) in files {
        let (stem, ext) = from_url(url);
        let shown = title.strip_suffix(&format!("({ext})")).unwrap_or(title).trim();
        let base = clean(if shown.is_empty() { &stem } else { shown }, 60);
        let base = base.strip_suffix(&format!(".{ext}")).unwrap_or(&base).to_string();
        names.push(format!("{number} - Fișier - {base}"));
    }
    let mut out = vec![];
    for ((title, url), name) in files.iter().zip(unique(names)) {
        let ext = from_url(url).1;
        let name = if ext.is_empty() { name } else { format!("{name}.{ext}") };
        let dest = dir.join(&name);
        if !dest.exists() && let Err(e) = site.net.download(url, None, &dest, cancel, &|_, _| {}) {
            check(cancel)?;
            problem(format!("Fișierul „{}”: {e:#}", if title.is_empty() { &name } else { title }));
            continue;
        }
        out.push((if title.is_empty() { name.clone() } else { title.clone() }, name));
    }
    Ok(out)
}

fn lesson(s: &Shared, p: &Plan, clips: &Sender<Clip>) -> Result<()> {
    if p.item.url.is_empty() { bail!("{LOCKED}") }
    let page = s.site.open(&p.item.url, s.cancel)?;
    let Some(c) = parse_content(&page, p.item.kind) else { bail!("{LOCKED}") };
    let number = p.stem.split(" - ").next().unwrap_or("00");
    let files = attachments(s.site, &p.dir, number, &c.files, s.cancel, &mut |e| s.problem(p.row, e))?;
    let mut media = vec![];
    let mut jobs = vec![];
    for (i, m) in c.media.iter().enumerate() {
        let stem = if i == 0 { p.stem.clone() } else { format!("{} ({})", p.stem, i + 1) };
        let ext = match m { Media::Direct(u) => from_url(u).1, Media::Player(_) => "mp4".into() };
        media.push((format!("{stem}.{ext}"), format!("{stem} - transcriere.txt"), m.url().to_string()));
        jobs.push(Clip { row: p.row, media: m.clone(), referer: page.url.clone(), base: p.dir.join(stem), title: p.item.title.clone(), place: p.place.clone() });
    }
    let note = (p.item.kind == Kind::Quiz).then_some("Acesta este un test. Se dă doar pe platformă, așa că aplicația nu l-a pornit.");
    if note.is_some() { s.note(p.row, "doar descrierea testului") }
    save::lesson(&s.site.net, &p.dir.join(format!("{}.html", p.stem)), &save::Lesson { title: &p.item.title, place: &p.place, url: &p.item.url, note }, &c, &media, &files)?;
    if !files.is_empty() { s.note(p.row, &if files.len() == 1 { "1 fișier".into() } else { format!("{} fișiere", files.len()) }) }
    s.rows[p.row].left.fetch_add(jobs.len(), Ordering::AcqRel);
    if !jobs.is_empty() { s.working(p.row, "Video la rând", 0.0) }
    for j in jobs { let _ = clips.send(j); }
    Ok(())
}

fn fetch(s: &Shared, c: Clip, sounds: &Sender<Sound>) {
    match prepare(s, &c) {
        Ok(Some(sound)) => { s.working(c.row, "Transcriere la rând", 0.0); let _ = sounds.send(sound); }
        Ok(None) => s.finish(c.row),
        Err(e) => { s.problem(c.row, format!("{e:#}")); s.finish(c.row) }
    }
}

/// Aduce video-ul și scoate sunetul. `None` dacă nu mai e nimic de transcris.
fn prepare(s: &Shared, c: &Clip) -> Result<Option<Sound>> {
    check(s.cancel)?;
    let ext = match &c.media { Media::Direct(u) => from_url(u).1, Media::Player(_) => "mp4".into() };
    let video = with_suffix(&c.base, &format!(".{ext}"));
    let text = with_suffix(&c.base, " - transcriere.txt");
    if !video.exists() {
        s.working(c.row, "Descarc video", 0.0);
        match &c.media {
            Media::Direct(u) => s.site.net.download(u, Some(&c.referer), &video, s.cancel, &throttled(|d, t| s.working(c.row, "Descarc video", if t > 0 { d as f32 / t as f32 } else { 0.0 })))?,
            Media::Player(u) => {
                let what = |m: &str, p: f32| s.working(c.row, if m.is_empty() { "Descarc video" } else { m }, p);
                // Lucrează într-un folder ascuns, ca să nu rămână bucăți printre lecții.
                let tmp = c.base.parent().unwrap().join(format!(".descarcare-{}", c.row));
                fs::create_dir_all(&tmp)?;
                let part = tmp.join(format!("{}.mp4", c.base.file_name().unwrap().to_string_lossy().bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32))));
                let r = s.tools.from_player(u, &c.referer, &part, s.cancel, &what).and_then(|_| Ok(fs::rename(&part, &video)?));
                let _ = fs::remove_dir_all(&tmp);
                r?;
            }
        }
    }
    if text.exists() { return Ok(None) }
    s.working(c.row, "Scot sunetul", 0.0);
    let Some(codec) = audio_codec(&s.tools.ffmpeg, &video, s.cancel)? else { s.note(c.row, "video fără sunet"); return Ok(None) };
    let file = if ["mp3", "m4a", "wav", "ogg", "aac"].contains(&ext.as_str()) { video } else {
        let audio = with_suffix(&c.base, ".m4a");
        if !audio.exists() { extract_audio(&s.tools.ffmpeg, &video, &codec, &audio, s.cancel)? }
        audio
    };
    Ok(Some(Sound { row: c.row, file, text, title: c.title.clone(), place: c.place.clone() }))
}

fn throttled(f: impl Fn(u64, u64)) -> impl Fn(u64, u64) {
    let last = std::cell::Cell::new(std::time::Instant::now());
    move |d, t| if d == t || last.get().elapsed().as_millis() > 200 { last.set(std::time::Instant::now()); f(d, t) }
}

fn transcribe_all(s: &Shared, whisper: &mut Transcriber, sounds: Receiver<Sound>) {
    let mut engine = String::new();
    for j in sounds {
        if check(s.cancel).is_ok() {
            s.working(j.row, "Transcriu", 0.0);
            let r = whisper.run(&j.file, s.cancel, &mut |p| s.working(j.row, "Transcriu", p))
                .and_then(|seg| save::transcript(&j.text, &j.title, &j.place, &seg));
            match r { Ok(()) => s.note(j.row, "transcris"), Err(e) => s.problem(j.row, format!("Transcriere: {e:#}")) }
            if engine != whisper.engine { engine = whisper.engine.clone(); s.send(Event::Engine(engine.clone())) }
        }
        s.finish(j.row);
    }
}

/// Cât timp lucrează aplicația, laptopul nu intră în repaus.
struct Awake;
impl Awake {
    fn new() -> Awake {
        #[cfg(windows)]
        unsafe { use windows_sys::Win32::System::Power::*; SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED); }
        Awake
    }
}
impl Drop for Awake {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe { use windows_sys::Win32::System::Power::*; SetThreadExecutionState(ES_CONTINUOUS); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_names_get_a_number() {
        assert_eq!(unique(vec!["A".into(), "a".into(), "B".into()]), vec!["A".to_string(), "a (2)".into(), "B".into()]);
    }
}
