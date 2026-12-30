//! Fluxul complet: citește cursurile, salvează lecțiile, descarcă trei video-uri în paralel și transcrie pe măsură ce vin.
use crate::browser::{Browser, Next, Opened, stream};
use crate::names::{self, clean, from_url, numbered, with_suffix};
use crate::net::{Net, check, expired, pause};
use crate::documents::{Found, Links, is_google};
use crate::slides::Deck;
use crate::site::{Content, Course, EMBED, Item, Kind, LOCKED, Media, Module, Outline, is_player};
use crate::tools::{Quality, Tools, audio_codec, extract_audio};
use crate::cloud::Cloud;
use crate::transcribe::{Segment, Transcriber};
use crate::{hls, save, whop};
use anyhow::{Result, anyhow, bail};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

const DOWNLOADS: usize = 3;
const UPLOADS: usize = 4;

pub struct Options {
    pub folder: PathBuf,
    pub quality: Quality,
    pub language: String,
    /// Cheia Deepgram, dacă transcrierea se face pe internet.
    pub cloud: Option<String>,
}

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

/// De unde vin cursurile: o platformă Tutor LMS sau Whop.
pub trait Source: Send + Sync {
    fn net(&self) -> &Net;
    fn names(&self) -> Names;
    fn outline(&self, course: &Course, cancel: &AtomicBool) -> Result<Outline>;
    /// `None` dacă platforma ține lecția blocată.
    fn lesson(&self, item: &Item, cancel: &AtomicBool) -> Result<Option<Content>>;
    fn leave(&self) {}
}

/// Regula de nume. La Whop e cea din aplicația Android, ca folderele copiate de pe tabletă să fie continuate.
#[derive(Clone, Copy, PartialEq)]
pub enum Names { Tutor, Whop }

impl Names {
    fn root(self, folder: &Path) -> PathBuf { if self == Names::Whop { folder.join("Whop") } else { folder.into() } }
    fn course(self, dir: &Path, title: &str) -> String { match self { Names::Tutor => clean(title, 45), Names::Whop => whop_name(dir, title, "Curs", &[""]) } }
    fn module(self, dir: &Path, i: usize, count: usize, title: &str) -> String {
        match self { Names::Tutor => numbered(i, count, title, 50), Names::Whop => whop_name(dir, &format!("{i:02} - {title}"), "Capitol", &[""]) }
    }
    fn lesson(self, dir: &Path, i: usize, count: usize, title: &str) -> String {
        match self { Names::Tutor => numbered(i, count, title, 60), Names::Whop => whop_name(dir, &format!("{i:02} - {title}"), "Lecție", &[".html", ".mp4"]) }
    }
}

/// Android permite 100 de octeți; pe Windows scurtez, dacă nu există deja varianta lungă.
fn whop_name(dir: &Path, raw: &str, fallback: &str, ends: &[&str]) -> String {
    let long = names::whop(raw, fallback, 100);
    if ends.iter().any(|e| dir.join(format!("{long}{e}")).exists()) { long } else { names::whop(raw, fallback, 72) }
}

struct Row { course: usize, name: String, left: AtomicUsize, problems: Mutex<Vec<String>>, notes: Mutex<Vec<String>> }

struct Clip { row: usize, media: Media, origin: Option<(Item, usize)>, referer: String, base: PathBuf, title: String, place: String }
struct Sound { row: usize, file: PathBuf, text: PathBuf, title: String, place: String }

struct Shared<'a> { net: &'a Net, links: &'a Links, source: Option<&'a dyn Source>, names: Names, tools: &'a Tools, temp: PathBuf, cancel: &'a AtomicBool, events: Sender<Event>, rows: Mutex<Vec<Arc<Row>>> }

impl Shared<'_> {
    fn send(&self, e: Event) { let _ = self.events.send(e); }
    fn working(&self, row: usize, what: &str, p: f32) { self.send(Event::State(row, State::Working(what.into(), p))) }
    fn row(&self, i: usize) -> Arc<Row> { self.rows.lock().unwrap()[i].clone() }
    fn note(&self, row: usize, n: &str) { self.row(row).notes.lock().unwrap().push(n.into()) }
    fn problem(&self, row: usize, p: String) { if check(self.cancel).is_ok() { self.row(row).problems.lock().unwrap().push(p) } }
    /// O parte a lecției e gata; la ultima, lecția primește starea finală.
    fn finish(&self, row: usize) {
        let r = self.row(row);
        if r.left.fetch_sub(1, Ordering::AcqRel) != 1 { return }
        let problems = r.problems.lock().unwrap();
        self.send(Event::State(row, if !problems.is_empty() { State::Problem(problems.join(" · ")) }
            else if check(self.cancel).is_err() { State::Waiting }
            else { State::Done(r.notes.lock().unwrap().join(" · ")) }));
    }
}

struct Plan { row: usize, item: Item, dir: PathBuf, stem: String, place: String }

pub fn run(source: &dyn Source, courses: &[Course], opt: &Options, cancel: &AtomicBool, events: Sender<Event>) {
    guard(cancel, &events, || work(source, courses, opt, cancel, &events));
}

/// „Lecție cu lecție”: salvează ce deschide omul în browser, până îl închide. `chapter` se poate schimba pe parcurs.
pub fn watch(course: &str, chapter: &Mutex<String>, opt: &Options, cancel: &AtomicBool, events: Sender<Event>) {
    guard(cancel, &events, || follow(course, chapter, opt, cancel, &events));
}

fn guard(cancel: &AtomicBool, events: &Sender<Event>, work: impl FnOnce() -> Result<usize>) {
    let _awake = Awake::new();
    let result = work();
    let stopped = check(cancel).is_err();
    let (problems, error) = match result { Ok(n) => (n, None), Err(e) => (0, (!stopped).then(|| format!("{e:#}"))) };
    let _ = events.send(Event::Finished { problems, stopped, error });
}

fn status_to(events: &Sender<Event>) -> impl Fn(&str, f32) + Sync + use<> { let e = events.clone(); move |s: &str, p: f32| { let _ = e.send(Event::Status(s.into(), p)); } }

fn work(source: &dyn Source, courses: &[Course], opt: &Options, cancel: &AtomicBool, events: &Sender<Event>) -> Result<usize> {
    let status = status_to(events);
    let names = source.names();
    let root = names.root(&opt.folder);
    fs::create_dir_all(&root).map_err(|e| anyhow!("Nu pot folosi folderul ales: {e}"))?;
    let (tools, voice) = ready(source.net(), opt, cancel, &status)?;

    let links = Links::default();
    let (mut plans, mut rows, mut course_problems): (Vec<Plan>, Vec<Arc<Row>>, Vec<Vec<String>>) = (vec![], vec![], vec![]);
    let course_dirs = unique(courses.iter().map(|c| names.course(&root, &c.title)).collect());
    for (ci, course) in courses.iter().enumerate() {
        status(&format!("Citesc modulele: {}", course.title), 0.0);
        let dir = root.join(&course_dirs[ci]);
        let mut missing = vec![];
        match source.outline(course, cancel) {
            Ok(o) => {
                let title = &course.title;
                fs::create_dir_all(&dir)?;
                for (name, url) in &o.extra { if let Err(e) = about(source, &links, &dir, name, url, title, cancel, &mut |p| missing.push(format!("{name}: {p}"))) { check(cancel)?; missing.push(format!("{name}: {e:#}")) } }
                for (mi, m) in o.modules.iter().enumerate() { module(&dir, title, ci, mi, o.modules.len(), m, source, &mut plans, &mut rows)?; }
            }
            Err(e) => { check(cancel)?; missing.push(format!("{}: {e:#}", course.title)) }
        }
        course_problems.push(missing);
    }
    for p in &plans { let _ = events.send(Event::Row { place: p.place.clone(), title: p.item.title.clone() }); }
    status("", 0.0);
    if plans.is_empty() { bail!("Nu am găsit lecții. {}", course_problems.concat().join(" · ")) }

    let shared = Shared { net: source.net(), links: &links, source: Some(source), names, tools: &tools, temp: opt.folder.join(".descarcare"), cancel, events: events.clone(), rows: Mutex::new(rows) };
    pipeline(&shared, voice, |clips| for p in &plans {
        if check(cancel).is_err() { shared.finish(p.row); continue }
        shared.working(p.row, "Citesc lecția", 0.0);
        if let Err(e) = lesson(&shared, source, p, clips) { shared.problem(p.row, format!("{e:#}")) }
        shared.finish(p.row);
        let _ = pause(cancel, 300);
    });
    let dirs: Vec<PathBuf> = course_dirs.iter().map(|d| root.join(d)).collect();
    report(&shared, &dirs, course_problems)
}

fn report(s: &Shared, dirs: &[PathBuf], course_problems: Vec<Vec<String>>) -> Result<usize> {
    let mut total = 0;
    for (ci, mut list) in course_problems.into_iter().enumerate() {
        for r in s.rows.lock().unwrap().iter().filter(|r| r.course == ci) { list.extend(r.problems.lock().unwrap().iter().map(|p| format!("{}: {p}", r.name))) }
        total += list.len();
        if check(s.cancel).is_ok() && dirs[ci].is_dir() { save::problems(&dirs[ci].join("00 - Probleme.txt"), &list)? }
    }
    Ok(total)
}

/// Cine transcrie: procesul local sau Deepgram.
enum Voice { Laptop(Transcriber), Internet(Cloud) }

fn ready(net: &Net, opt: &Options, cancel: &AtomicBool, status: &(dyn Fn(&str, f32) + Sync)) -> Result<(Tools, Voice)> {
    let Some(key) = &opt.cloud else {
        let tools = Tools::prepare(net, Some(opt.quality), cancel, status)?;
        let whisper = Transcriber::new(&tools, &opt.language);
        return Ok((tools, Voice::Laptop(whisper)));
    };
    status("Verific cheia Deepgram", 0.0);
    let cloud = Cloud::new(key, &opt.language);
    cloud.verify(cancel)?;
    Ok((Tools::prepare(net, None, cancel, status)?, Voice::Internet(cloud)))
}

/// Trei descărcări în paralel, cât timp `feed` trimite video-uri. Transcrierile: una pe laptop sau mai multe pe internet.
fn pipeline(shared: &Shared, voice: Voice, feed: impl FnOnce(&Sender<Clip>)) {
    let (clips_in, clips) = channel::<Clip>();
    let (sound_in, sounds) = channel::<Sound>();
    let clips = Arc::new(Mutex::new(clips));
    std::thread::scope(|t| {
        for _ in 0..DOWNLOADS {
            let (clips, sound_in) = (clips.clone(), sound_in.clone());
            t.spawn(move || loop {
                let Ok(clip) = clips.lock().unwrap().recv() else { break };
                fetch(shared, clip, &sound_in);
            });
        }
        drop(sound_in);
        let sounds = Arc::new(Mutex::new(sounds));
        match voice {
            Voice::Laptop(mut whisper) => { t.spawn(move || {
                let mut engine = String::new();
                transcribe_all(shared, &sounds, &mut |j| {
                    let r = whisper.run(&j.file, shared.cancel, &mut |p| shared.working(j.row, "Transcriu", p));
                    if engine != whisper.engine { engine = whisper.engine.clone(); shared.send(Event::Engine(engine.clone())) }
                    r
                })
            }); }
            Voice::Internet(cloud) => {
                shared.send(Event::Engine("internet, cu Deepgram".into()));
                let _ = fs::create_dir_all(&shared.temp);
                let cloud = Arc::new(cloud);
                for _ in 0..UPLOADS {
                    let (cloud, sounds) = (cloud.clone(), sounds.clone());
                    t.spawn(move || transcribe_all(shared, &sounds, &mut |j| cloud.run(&shared.tools.ffmpeg, &j.file, &shared.temp.join(format!("{}.ogg", short(&j.text))), shared.cancel)));
                }
            }
        }
        feed(&clips_in);
        drop(clips_in);
    });
    let _ = fs::remove_dir(&shared.temp);
}

fn follow(course: &str, chapter: &Mutex<String>, opt: &Options, cancel: &AtomicBool, events: &Sender<Event>) -> Result<usize> {
    let status = status_to(events);
    let names = Names::Whop;
    let root = names.root(&opt.folder);
    fs::create_dir_all(&root).map_err(|e| anyhow!("Nu pot folosi folderul ales: {e}"))?;
    let net = Net::new();
    let (tools, voice) = ready(&net, opt, cancel, &status)?;
    let dir = root.join(names.course(&root, course));
    status("Pornesc browserul", 0.0);
    let mut browser = Browser::open(&net, cancel)?;
    let links = Links::default();
    let shared = Shared { net: &net, links: &links, source: None, names, tools: &tools, temp: opt.folder.join(".descarcare"), cancel, events: events.clone(), rows: Mutex::default() };
    status("Conectează-te în browser și deschide lecțiile pe rând. Când ai terminat, închide browserul", 0.0);
    pipeline(&shared, voice, |clips| std::thread::scope(|t| {
        // Salvarea are firul ei: browserul nu trebuie să aștepte după un fișier mare.
        let (lessons, queue) = channel::<(Opened, String)>();
        let (shared, dir) = (&shared, &dir);
        t.spawn(move || { let mut seen = Seen::default(); for (l, chapter) in queue { opened(shared, dir, course, &chapter, l, &mut seen, clips) } });
        while check(cancel).is_ok() {
            match browser.next() {
                Next::Lesson(l) => { let _ = lessons.send((l, chapter.lock().unwrap().trim().to_string())); }
                Next::Nothing => {}
                Next::Closed => break,
            }
        }
        drop(browser);
        status(if check(cancel).is_ok() { "Browserul e închis. Termin ce e la rând" } else { "" }, 0.0);
    }));
    report(&shared, &[dir], vec![vec![]])
}

#[derive(Default)]
struct Seen { lessons: HashMap<String, (Plan, usize)>, parts: HashSet<String>, known: HashSet<String> }

/// O lecție deschisă în browser. La a doua deschidere aduce doar ce lipsește.
fn opened(s: &Shared, dir: &Path, course: &str, chapter: &str, l: Opened, seen: &mut Seen, clips: &Sender<Clip>) {
    let mut c = l.content;
    // Playerul cere întâi lista de calități, apoi una dintre ele: a doua nu e alt video.
    for m in &c.media {
        if let Media::Stream(u, r) = m && let Some(id) = stream(u) && seen.known.insert(id)
            && let Ok((at, text)) = s.net.playlist(u, r, s.cancel) && let Ok(hls::Playlist::Master { variants, audio }) = hls::parse(&text, &at) {
            seen.parts.extend(variants.iter().map(|v| &v.uri).chain(audio.iter().filter_map(|a| a.uri.as_ref())).filter_map(|u| stream(u)));
        }
    }
    c.media.retain(|m| stream(m.url()).is_none_or(|id| !seen.parts.contains(&id)));
    let key = format!("{} {}", l.key, l.title);
    let (n, mut from) = (c.media.len(), 0);
    if let Some((p, had)) = seen.lessons.get(&key) {
        let r = s.row(p.row);
        let idle = r.left.load(Ordering::Acquire) == 0;
        let failed = idle && !r.problems.lock().unwrap().is_empty();
        if !(n > *had || (failed && n >= *had)) { return }
        if failed { r.problems.lock().unwrap().clear() } else { from = *had }
        r.notes.lock().unwrap().clear();
        r.left.fetch_add(1, Ordering::AcqRel);
    } else {
        let (folder, place) = if chapter.is_empty() { (dir.to_path_buf(), course.to_string()) } else { (dir.join(next_name(dir, chapter, None)), format!("{course} › {chapter}")) };
        if let Err(e) = fs::create_dir_all(&folder) { s.send(Event::Status(format!("Nu pot scrie în folder: {e}"), 0.0)); return }
        let stem = next_name(&folder, &l.title, Some(&c.page));
        let mut rows = s.rows.lock().unwrap();
        rows.push(Arc::new(Row { course: 0, name: if chapter.is_empty() { stem.clone() } else { format!("{chapter} / {stem}") }, left: AtomicUsize::new(1), problems: Mutex::default(), notes: Mutex::default() }));
        let row = rows.len() - 1;
        drop(rows);
        s.send(Event::Row { place: place.clone(), title: l.title.clone() });
        seen.lessons.insert(key.clone(), (Plan { row, item: Item { title: l.title, url: c.page.clone(), kind: Kind::Lesson }, dir: folder, stem, place }, n));
    }
    let (p, had) = seen.lessons.get_mut(&key).unwrap();
    *had = n;
    s.working(p.row, "Citesc lecția", 0.0);
    if let Err(e) = keep(s, p, c, from, clips) { s.problem(p.row, format!("{e:#}")) }
    s.finish(p.row);
}

/// `NN - Titlu`: numărul următor din folder sau numele existent, dacă lecția (după adresa ei) ori capitolul sunt deja acolo.
fn next_name(dir: &Path, title: &str, page: Option<&str>) -> String {
    let mut last = 0;
    for name in fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()) {
        let Some((n, rest)) = name.split_once(" - ").and_then(|(n, r)| Some((n.parse::<usize>().ok()?, r))) else { continue };
        last = last.max(n);
        let same = |s: &str| [72, 100].iter().any(|max| names::whop(&format!("{n:02} - {title}"), "", *max) == s);
        match page {
            None if !rest.is_empty() && same(&name) => return name,
            Some(url) => if let Some(stem) = name.strip_suffix(".html").filter(|s| same(s)) && fs::read_to_string(dir.join(&name)).is_ok_and(|h| h.contains(&format!("href=\"{}\"", crate::site::escape(url)))) { return stem.into() },
            _ => {}
        }
    }
    names::whop(&format!("{:02} - {title}", last + 1), "Lecție", 72)
}

/// Două cursuri sau module cu același nume nu ajung în același folder.
fn unique(names: Vec<String>) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    names.into_iter().map(|n| { let k = seen.entry(n.to_lowercase()).or_insert(0); *k += 1; if *k > 1 { format!("{n} ({k})") } else { n } }).collect()
}

#[allow(clippy::too_many_arguments)]
fn about(source: &dyn Source, links: &Links, dir: &Path, name: &str, url: &str, place: &str, cancel: &AtomicBool, problem: &mut dyn FnMut(String)) -> Result<()> {
    let Some(mut c) = source.lesson(&Item { title: name.into(), url: url.into(), kind: Kind::Other }, cancel)? else { return Ok(()) };
    if c.body.is_empty() && c.files.is_empty() { return Ok(()) }
    c.links.extend(c.media.drain(..).map(|m| ("Video".to_string(), m.url().to_string())));
    for m in &c.missing { problem(m.clone()) }
    let g = gather(source.net(), links, Names::Tutor, "00", &format!("00 - {name}"), name, &mut c, cancel, problem)?;
    let files = attachments(source.net(), dir, g.files, cancel, problem)?;
    save::lesson(source.net(), &dir.join(format!("00 - {name}.html")), &save::Lesson { title: name, place, url, note: None }, &c, &[], &files)
}

#[allow(clippy::too_many_arguments)]
fn module(dir: &Path, course: &str, ci: usize, mi: usize, count: usize, m: &Module, source: &dyn Source, plans: &mut Vec<Plan>, rows: &mut Vec<Arc<Row>>) -> Result<()> {
    if m.items.is_empty() { return Ok(()) }
    let names = source.names();
    let folder = names.module(dir, mi + 1, count, &m.title);
    let mdir = dir.join(&folder);
    fs::create_dir_all(&mdir)?;
    let place = format!("{course} › {}", m.title);
    if !m.summary.is_empty() {
        let c = Content { body: format!("<p>{}</p>", crate::site::escape(&m.summary)), ..Default::default() };
        save::lesson(source.net(), &mdir.join("00 - Despre modul.html"), &save::Lesson { title: &m.title, place: course, url: &m.items[0].url, note: None }, &c, &[], &[])?;
    }
    for (i, item) in m.items.iter().enumerate() {
        plans.push(Plan { row: rows.len(), item: item.clone(), dir: mdir.clone(), stem: names.lesson(&mdir, i + 1, m.items.len(), &item.title), place: place.clone() });
        rows.push(Arc::new(Row { course: ci, name: format!("{folder} / {}", item.title), left: AtomicUsize::new(1), problems: Mutex::default(), notes: Mutex::default() }));
    }
    Ok(())
}

const PARTIAL: &str = "Folderul Google Drive e foarte mare: am luat doar o parte. Restul se descarcă din browser, din linkul lecției";

/// Un fișier de adus lângă lecție: `stem.ext`.
struct Attached { title: String, url: String, stem: String, ext: String, deck: Option<Box<Deck>> }

#[derive(Default)]
struct Gathered {
    files: Vec<Attached>,
    /// Playerele care s-au dovedit documente, după poziția în lecție.
    documents: HashSet<usize>,
    /// Video-uri găsite în linkuri: (numele fișierului, video).
    videos: Vec<(String, Media)>,
}

impl Gathered {
    /// Prezentarea devine PDF, iar textul ei intră în pagina lecției.
    fn deck(&mut self, body: &mut String, deck: Box<Deck>, title: String, url: String, stem: String, problem: &mut dyn FnMut(String)) {
        if deck.absent > 0 { problem(format!("Prezentarea „{title}”: lipsesc {} slide-uri din pagina publicată", deck.absent)) }
        body.push_str(&deck.html());
        self.files.push(Attached { title, url, stem, ext: "pdf".into(), deck: Some(deck) });
    }
}

/// Strânge fișierele platformei și documentele din playere și din linkuri. Ce nu e fișier rămâne link.
#[allow(clippy::too_many_arguments)]
fn gather(net: &Net, links: &Links, style: Names, number: &str, stem: &str, lesson: &str, c: &mut Content, cancel: &AtomicBool, problem: &mut dyn FnMut(String)) -> Result<Gathered> {
    let mut g = Gathered::default();
    for (title, url) in &c.files {
        let (stem, ext) = if style == Names::Whop { whop::file_name(number, title, url) } else {
            let (from_link, mut ext) = from_url(url);
            if ext.is_empty() && let Ok(Found::File { ext: e, .. }) = links.look(net, url, "", cancel) { ext = e }
            let shown = title.strip_suffix(&format!("({ext})")).or(title.strip_suffix("()")).unwrap_or(title).trim();
            let base = clean(if shown.is_empty() { &from_link } else { shown }, 60);
            (format!("{number} - Fișier - {}", base.strip_suffix(&format!(".{ext}")).unwrap_or(&base)), ext)
        };
        g.files.push(Attached { title: title.clone(), url: url.clone(), stem, ext, deck: None });
    }
    let named = |name: &str| if style == Names::Whop { format!("{number} - {}", names::whop(name, "fisier", 60)) } else { format!("{number} - Fișier - {}", clean(name, 60)) };
    let mut queue: std::collections::VecDeque<(String, String)> = Default::default();

    for (i, m) in c.media.iter().enumerate() {
        let Media::Player(u) = m else { continue };
        let Ok(at) = url::Url::parse(u) else { continue };
        let google = is_google(&at);
        if !google && is_player(&at) { continue }
        let found = match links.look(net, u, "", cancel) {
            Ok(f) => f,
            Err(e) => { check(cancel)?; if !google { continue } Found::Refused(format!("{e:#}")) }
        };
        let at_player = |i: usize| if i == 0 { stem.to_string() } else { format!("{stem} ({})", i + 1) };
        match found {
            Found::Video { .. } | Found::Page => continue,
            Found::File { url, ext, .. } => g.files.push(Attached { title: lesson.into(), url, stem: at_player(i), ext, deck: None }),
            Found::Slides(deck, url) => {
                c.links.extend(deck.links());
                g.deck(&mut c.body, deck, lesson.into(), url, at_player(i), problem);
            }
            Found::Folder(list, all) => { if !all { problem(PARTIAL.into()) } queue.extend(list) }
            Found::Text(html) => c.body.push_str(&html),
            Found::Refused(why) => problem(why),
        }
        g.documents.insert(i);
        c.links.push(("Documentul original".into(), u.clone()));
    }

    let own = url::Url::parse(&c.page).ok().and_then(|u| u.host_str().map(|h| h.strip_prefix("www.").unwrap_or(h).to_string())).unwrap_or_default();
    let mut seen: HashSet<String> = g.documents.iter().map(|i| c.media[*i].url().to_string()).collect();
    queue.extend(c.links.iter().cloned());
    while let Some((title, link)) = queue.pop_front() {
        check(cancel)?;
        if !seen.insert(link.clone()) { continue }
        let label = if title.is_empty() { link.as_str() } else { title.as_str() };
        match links.look(net, &link, &own, cancel) {
            Err(e) => { check(cancel)?; problem(format!("Linkul „{label}”: {e:#}")) }
            Ok(Found::Refused(why)) => problem(format!("Linkul „{label}”: {why}")),
            Ok(Found::Page) => if title == EMBED { problem(format!("Conținut inclus în lecție, care nu e fișier: am păstrat doar linkul {link}")) },
            Ok(Found::Folder(list, all)) => { if !all { problem(PARTIAL.into()) } for x in list.into_iter().rev() { queue.push_front(x) } }
            Ok(Found::Text(html)) => c.body.push_str(&format!("<h2>{}</h2>{html}", crate::site::escape(label))),
            Ok(Found::Video { media, name }) => g.videos.push((named(if name.is_empty() { &title } else { &name }), media)),
            Ok(Found::File { url, name, ext }) => {
                if g.files.iter().any(|f| f.url == url) { continue }
                // Un link „aici” nu spune nimic; atunci rămâne numele din adresă.
                let name = if !name.is_empty() { name } else if title.chars().count() > 5 && !title.contains("://") && title != EMBED { title } else { from_url(&link).0 };
                g.files.push(Attached { stem: named(&name), title: name, url, ext, deck: None });
            }
            Ok(Found::Slides(deck, url)) => {
                if g.files.iter().any(|f| f.url == url) { continue }
                let name = if !deck.title.is_empty() { deck.title.clone() } else if title.is_empty() || title == EMBED { lesson.to_string() } else { title };
                g.deck(&mut c.body, deck, name.clone(), url, named(&name), problem);
            }
        }
    }
    Ok(g)
}

fn attachments(net: &Net, dir: &Path, files: Vec<Attached>, cancel: &AtomicBool, problem: &mut dyn FnMut(String)) -> Result<Vec<(String, String)>> {
    let names = unique(files.iter().map(|f| f.stem.clone()).collect());
    let mut out = vec![];
    for (f, stem) in files.into_iter().zip(names) {
        let name = if f.ext.is_empty() { stem } else { format!("{stem}.{}", f.ext) };
        let dest = dir.join(&name);
        let made = if dest.exists() { Ok(0) } else if let Some(d) = &f.deck { d.save(net, &dest, cancel) } else { net.download(&f.url, None, &dest, cancel, &|_, _| {}).map(|_| 0) };
        if let Ok(lost @ 1..) = made { problem(format!("Prezentarea „{}”: {lost} imagini nu s-au putut lua. Șterge PDF-ul și pornește din nou ca să reîncerci", f.title)) }
        if let Err(e) = made {
            check(cancel)?;
            if f.title.trim_end().ends_with("()") && crate::net::not_a_file(&e) { problem(crate::site::no_file(&f.title)); continue }
            problem(format!("Fișierul „{}”: {e:#}", if f.title.is_empty() { &name } else { &f.title }));
            continue;
        }
        out.push((if f.title.is_empty() { name.clone() } else { f.title }, name));
    }
    Ok(out)
}

fn lesson(s: &Shared, source: &dyn Source, p: &Plan, clips: &Sender<Clip>) -> Result<()> {
    if p.item.url.is_empty() { bail!("{LOCKED}") }
    let Some(c) = source.lesson(&p.item, s.cancel)? else { bail!("{LOCKED}") };
    keep(s, p, c, 0, clips)
}

/// Scrie pagina lecției și fișierele ei, apoi pune la rând video-urile de la `from` încolo.
fn keep(s: &Shared, p: &Plan, mut c: Content, from: usize, clips: &Sender<Clip>) -> Result<()> {
    let number = if s.names == Names::Whop { &p.stem } else { p.stem.split(" - ").next().unwrap_or("00") };
    let g = gather(s.net, s.links, s.names, number, &p.stem, &p.item.title, &mut c, s.cancel, &mut |e| s.problem(p.row, e))?;
    let files = attachments(s.net, &p.dir, g.files, s.cancel, &mut |e| s.problem(p.row, e))?;
    for m in &c.missing { s.problem(p.row, m.clone()) }
    let own = c.media.iter().enumerate().filter(|(i, _)| !g.documents.contains(i))
        .map(|(i, m)| (Some(i), if i == 0 { p.stem.clone() } else { format!("{} ({})", p.stem, i + 1) }, m.clone()));
    let mut media = vec![];
    let mut jobs = vec![];
    for (i, stem, m) in own.chain(g.videos.into_iter().map(|(stem, m)| (None, stem, m))) {
        media.push((format!("{stem}.{}", m.extension()), format!("{stem} - transcriere.txt"), if let Media::Stream(..) = m { String::new() } else { m.url().to_string() }));
        if i.is_some_and(|i| i < from) { continue }
        jobs.push(Clip { row: p.row, media: m, origin: s.source.and(i).map(|i| (p.item.clone(), i)), referer: c.page.clone(), base: p.dir.join(stem), title: p.item.title.clone(), place: p.place.clone() });
    }
    let note = (p.item.kind == Kind::Quiz).then_some("Acesta este un test. Se dă doar pe platformă, așa că aplicația nu l-a pornit.");
    if note.is_some() { s.note(p.row, "doar descrierea testului") }
    save::lesson(s.net, &p.dir.join(format!("{}.html", p.stem)), &save::Lesson { title: &p.item.title, place: &p.place, url: &c.page, note }, &c, &media, &files)?;
    if files.is_empty() && media.is_empty() && c.missing.is_empty() && !c.body.contains("<img") && c.body.split('<').all(|t| t.split_once('>').map_or(t, |x| x.1).trim().is_empty()) { s.note(p.row, "pagină goală pe platformă") }
    if !files.is_empty() { s.note(p.row, &if files.len() == 1 { "1 fișier".into() } else { format!("{} fișiere", files.len()) }) }
    s.row(p.row).left.fetch_add(jobs.len(), Ordering::AcqRel);
    if !jobs.is_empty() { s.working(p.row, "Video la rând", 0.0) }
    for j in jobs { let _ = clips.send(j); }
    Ok(())
}

/// Linkurile semnate expiră cât timp lecția stă la rând: cere lecția din nou.
fn renewed(s: &Shared, c: &Clip) -> Option<(String, String)> {
    let (item, i) = c.origin.as_ref()?;
    match s.source?.lesson(item, s.cancel).ok()??.media.into_iter().nth(*i)? { Media::Stream(u, r) => Some((u, r)), _ => None }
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
    let ext = c.media.extension();
    let video = with_suffix(&c.base, &format!(".{ext}"));
    let text = with_suffix(&c.base, " - transcriere.txt");
    if !video.exists() {
        s.working(c.row, "Descarc video", 0.0);
        match &c.media {
            Media::Direct(u) => s.net.download(u, Some(&c.referer), &video, s.cancel, &throttled(|d, t| s.working(c.row, "Descarc video", if t > 0 { d as f32 / t as f32 } else { 0.0 })))?,
            Media::Stream(u, r) => {
                let tmp = s.temp.join(short(&video));
                let get = |u: &str, r: &str| hls::download(s.net, &s.tools.ffmpeg, u, r, &tmp, &video, s.cancel, &|p| s.working(c.row, "Descarc video", p));
                match get(u, r) {
                    Err(e) if expired(&e) => { let (u, r) = renewed(s, c).ok_or_else(|| anyhow!("Linkul video-ului a expirat. Deschide din nou lecția"))?; get(&u, &r)? }
                    r => r?,
                }
            }
            Media::Player(u) => {
                let what = |m: &str, p: f32| s.working(c.row, if m.is_empty() { "Descarc video" } else { m }, p);
                // Lucrează într-un folder ascuns, ca să nu rămână bucăți printre lecții.
                let tmp = c.base.parent().unwrap().join(format!(".descarcare-{}", c.row));
                fs::create_dir_all(&tmp)?;
                let part = tmp.join(format!("{}.mp4", short(&video)));
                let r = s.tools.from_player(u, &c.referer, &part, s.cancel, &what).and_then(|_| Ok(fs::rename(&part, &video)?));
                let _ = fs::remove_dir_all(&tmp);
                // Linkul în raport arată ce player lipsește.
                r.map_err(|e| if !url::Url::parse(u).is_ok_and(|x| is_player(&x)) { anyhow!("{e}: {u}") } else { e })?;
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

/// Nume scurt și stabil pentru fișierele de lucru.
fn short(p: &Path) -> String { format!("{:016x}", p.to_string_lossy().bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))) }

fn throttled(f: impl Fn(u64, u64)) -> impl Fn(u64, u64) {
    let last = std::cell::Cell::new(std::time::Instant::now());
    move |d, t| if d == t || last.get().elapsed().as_millis() > 200 { last.set(std::time::Instant::now()); f(d, t) }
}

fn transcribe_all(s: &Shared, sounds: &Mutex<Receiver<Sound>>, run: &mut dyn FnMut(&Sound) -> Result<Vec<Segment>>) {
    loop {
        let Ok(j) = sounds.lock().unwrap().recv() else { break };
        if check(s.cancel).is_ok() {
            s.working(j.row, "Transcriu", 0.0);
            match run(&j).and_then(|seg| save::transcript(&j.text, &j.title, &j.place, &seg)) { Ok(()) => s.note(j.row, "transcris"), Err(e) => s.problem(j.row, format!("Transcriere: {e:#}")) }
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
    fn numbers_continue_and_opened_lessons_are_recognised() {
        let d = std::env::temp_dir().join(format!("cursuri-test-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        assert_eq!(next_name(&d, "Intro?", Some("https://whop.com/a")), "01 - Intro");
        fs::write(d.join("04 - Intro.html"), "<a href=\"https://whop.com/a\">").unwrap();
        assert_eq!(next_name(&d, "Intro", Some("https://whop.com/a")), "04 - Intro");
        assert_eq!(next_name(&d, "Intro", Some("https://whop.com/b")), "05 - Intro");
        fs::create_dir(d.join("07 - Capitol")).unwrap();
        assert_eq!(next_name(&d, "Capitol", None), "07 - Capitol");
        assert_eq!(Names::Whop.lesson(&d, 4, 9, "Intro"), "04 - Intro");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn same_names_get_a_number() {
        assert_eq!(unique(vec!["A".into(), "a".into(), "B".into()]), vec!["A".to_string(), "a (2)".into(), "B".into()]);
    }
}
