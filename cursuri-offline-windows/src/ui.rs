//! Fereastra: conectarea la platformă sau la Whop, alegerea cursurilor și mersul descărcării.
use crate::cloud;
use crate::job::{self, Event, Options, Source, State};
use crate::site::{Course, Site, start_url};
use crate::tools::{self, Quality};
use crate::whop::{self, Whop};
use eframe::egui::{self, Align, Color32, CornerRadius, FontId, Layout, Margin, RichText, Stroke, TextEdit, Vec2, vec2};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

const ROW: f32 = 50.0;
/// Adresa platformei poate fi pusă la compilare, ca să fie deja completată.
const ADDRESS: &str = match option_env!("CURSURI_ADRESA") { Some(a) => a, None => "" };

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Saved { address: String, user: String, folder: PathBuf, quality: Quality, language: String, cloud: bool, whop: bool, whop_id: String, whop_link: String, whop_course: String }

impl Default for Saved {
    fn default() -> Self {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default();
        Saved { address: ADDRESS.into(), user: String::new(), folder: home.join("Cursuri offline"), quality: Quality::Best, language: "ro".into(), cloud: false, whop: false, whop_id: String::new(), whop_link: String::new(), whop_course: String::new() }
    }
}

type Login = Result<(Arc<dyn Source>, Vec<Course>), String>;

enum Screen { Login, Courses, Work }

struct Line { place: String, title: String, state: State }

struct App {
    saved: Saved,
    pass: String,
    /// Cheia scrisă acum; `has_key` înseamnă că una e deja salvată, criptată.
    key: String,
    has_key: bool,
    screen: Screen,
    login: Option<Receiver<Login>>,
    error: Option<String>,
    source: Option<Arc<dyn Source>>,
    connected: bool,
    /// Lecțiile sunt deschise de om în browser, nu citite din cuprins.
    watching: bool,
    chapter: Arc<Mutex<String>>,
    courses: Vec<(Course, bool)>,
    events: Option<Receiver<Event>>,
    cancel: Arc<AtomicBool>,
    status: (String, f32),
    engine: String,
    lines: Vec<Line>,
    finished: Option<(usize, bool, Option<String>)>,
    only_problems: bool,
}

struct Theme { ink: Color32, soft: Color32, line: Color32, card: Color32, back: Color32, accent: Color32, on_accent: Color32, bad: Color32 }
const LIGHT: Theme = Theme { ink: Color32::from_rgb(28, 32, 36), soft: Color32::from_rgb(94, 102, 110), line: Color32::from_rgb(218, 222, 226), card: Color32::WHITE, back: Color32::from_rgb(243, 245, 246), accent: Color32::from_rgb(15, 98, 92), on_accent: Color32::WHITE, bad: Color32::from_rgb(171, 45, 32) };
const DARK: Theme = Theme { ink: Color32::from_rgb(232, 235, 237), soft: Color32::from_rgb(160, 168, 175), line: Color32::from_rgb(62, 68, 73), card: Color32::from_rgb(35, 39, 42), back: Color32::from_rgb(24, 27, 29), accent: Color32::from_rgb(94, 200, 188), on_accent: Color32::from_rgb(10, 32, 30), bad: Color32::from_rgb(255, 146, 130) };

fn theme(ui: &egui::Ui) -> &'static Theme { if ui.visuals().dark_mode { &DARK } else { &LIGHT } }

fn style(ctx: &egui::Context) {
    // Fontul Windows are toate diacriticele; altfel rămâne cel inclus.
    let mut fonts = egui::FontDefinitions::default();
    for (key, file) in [("segoe", "segoeui.ttf"), ("segoe-bold", "seguisb.ttf")] {
        let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
        if let Ok(data) = std::fs::read(format!("{dir}\\Fonts\\{file}")) {
            fonts.font_data.insert(key.into(), Arc::new(egui::FontData::from_owned(data)));
            if key == "segoe" { fonts.families.get_mut(&egui::FontFamily::Proportional).unwrap().insert(0, key.into()) }
        }
    }
    let mut bold = fonts.families[&egui::FontFamily::Proportional].clone();
    if fonts.font_data.contains_key("segoe-bold") { bold.insert(0, "segoe-bold".into()) }
    fonts.families.insert(egui::FontFamily::Name("bold".into()), bold);
    ctx.set_fonts(fonts);
    for (mode, t) in [(egui::Theme::Light, &LIGHT), (egui::Theme::Dark, &DARK)] {
        ctx.style_mut_of(mode, |s| {
            for (k, size) in [(egui::TextStyle::Body, 15.5), (egui::TextStyle::Button, 15.5), (egui::TextStyle::Small, 13.0)] { s.text_styles.insert(k, FontId::proportional(size)); }
            s.spacing.item_spacing = vec2(10.0, 8.0);
            s.spacing.button_padding = vec2(14.0, 8.0);
            s.spacing.interact_size.y = 34.0;
            s.spacing.icon_width = 18.0;
            let v = &mut s.visuals;
            v.override_text_color = Some(t.ink);
            v.panel_fill = t.back;
            v.window_fill = t.card;
            v.extreme_bg_color = t.card;
            v.selection.bg_fill = t.accent.gamma_multiply(0.35);
            v.selection.stroke = Stroke::new(1.0, t.ink);
            v.hyperlink_color = t.accent;
            for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] { w.corner_radius = CornerRadius::same(6); w.expansion = 0.0; w.bg_stroke = Stroke::new(1.0, t.line); }
            v.widgets.inactive.weak_bg_fill = t.card;
            v.widgets.inactive.bg_fill = t.card;
            v.widgets.hovered.bg_stroke = Stroke::new(1.0, t.soft);
            v.widgets.active.bg_stroke = Stroke::new(1.5, t.accent);
        });
    }
}

fn bold(s: impl Into<String>, size: f32) -> RichText { RichText::new(s).font(FontId::new(size, egui::FontFamily::Name("bold".into()))) }

fn primary(ui: &mut egui::Ui, enabled: bool, label: &str) -> bool {
    let t = theme(ui);
    ui.add_enabled(enabled, egui::Button::new(RichText::new(label).color(t.on_accent).size(16.0)).fill(t.accent).stroke(Stroke::NONE).min_size(vec2(150.0, 40.0))).clicked()
}

fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let t = theme(ui);
    egui::Frame::new().fill(t.card).stroke(Stroke::new(1.0, t.line)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(20)).show(ui, |ui| { ui.set_width(ui.available_width()); add(ui) });
}

fn field(ui: &mut egui::Ui, label: &str, value: &mut String, password: bool) -> egui::Response {
    let id = ui.label(RichText::new(label).color(theme(ui).soft)).id;
    let r = ui.add(TextEdit::singleline(value).password(password).desired_width(f32::INFINITY).margin(Margin::symmetric(10, 8))).labelled_by(id);
    // Meniul de la clic dreapta. Comanda ajunge la câmpul care are focusul.
    r.context_menu(|ui| {
        let mut item = |name: &str, command: egui::ViewportCommand| if ui.button(name).clicked() { r.request_focus(); ui.ctx().send_viewport_cmd(command); ui.close() };
        item("Lipește", egui::ViewportCommand::RequestPaste);
        if !password { item("Copiază", egui::ViewportCommand::RequestCopy); item("Decupează", egui::ViewportCommand::RequestCut) }
        if ui.button("Șterge tot").clicked() { value.clear(); r.request_focus(); ui.close() }
    });
    r
}

fn bar(ui: &mut egui::Ui, p: f32) {
    let t = theme(ui);
    ui.add(egui::ProgressBar::new(p.clamp(0.0, 1.0)).desired_height(8.0).fill(t.accent).corner_radius(CornerRadius::same(4)));
}

fn lessons(n: usize) -> String { if n == 1 { "o lecție".into() } else if n % 100 >= 20 || (n % 100 == 0 && n > 0) { format!("{n} de lecții") } else { format!("{n} lecții") } }

impl App {
    fn new(ctx: &egui::Context) -> App {
        style(ctx);
        let mut saved: Saved = std::fs::read(tools::home().join("setari.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if saved.address.is_empty() { saved.address = ADDRESS.into() }
        App { saved, pass: String::new(), key: String::new(), has_key: cloud::saved_key().is_some(), screen: Screen::Login, login: None, error: None, source: None, connected: whop::connected(), watching: false, chapter: Arc::default(), courses: vec![], events: None, cancel: Arc::default(), status: Default::default(), engine: String::new(), lines: vec![], finished: None, only_problems: false }
    }

    fn store(&self) {
        let _ = std::fs::create_dir_all(tools::home());
        let _ = std::fs::write(tools::home().join("setari.json"), serde_json::to_vec_pretty(&self.saved).unwrap_or_default());
    }

    fn connect(&mut self, ctx: &egui::Context, work: impl FnOnce(&AtomicBool) -> anyhow::Result<(Arc<dyn Source>, Vec<Course>)> + Send + 'static) {
        self.error = None;
        self.store();
        self.cancel = Arc::default();
        let (tx, rx) = channel();
        let (cancel, ctx) = (self.cancel.clone(), ctx.clone());
        std::thread::spawn(move || { let _ = tx.send(work(&cancel).map_err(|e| format!("{e:#}"))); ctx.request_repaint(); });
        self.login = Some(rx);
    }

    fn open_whop(&mut self, ctx: &egui::Context) {
        let (id, link) = (self.saved.whop_id.trim().to_string(), self.saved.whop_link.clone());
        if whop::reference(&link).is_none() { self.error = Some("Linkul nu e al unui curs Whop. Deschide cursul în browser și copiază adresa de sus".into()); return }
        self.connect(ctx, move |cancel| {
            let w = Whop::new(&id);
            if !whop::connected() { w.connect(cancel, &crate::system::open)? }
            let courses = w.courses(&link, cancel)?;
            Ok((Arc::new(w), courses))
        });
    }

    fn sign_in(&mut self, ctx: &egui::Context) {
        self.error = None;
        let start = match start_url(&self.saved.address) { Ok(u) => u, Err(e) => { self.error = Some(e.to_string()); return } };
        let (user, pass) = (self.saved.user.clone(), self.pass.clone());
        self.connect(ctx, move |cancel| Site::login(start, &user, &pass, cancel).map(|(s, c)| (Arc::new(s) as Arc<dyn Source>, c)));
    }

    fn begin(&mut self) {
        self.error = None;
        if self.saved.cloud && !self.has_key {
            if let Err(e) = cloud::save_key(&self.key) { self.error = Some(format!("{e:#}")); return }
            self.has_key = true;
            self.key.clear();
        }
        let key = if self.saved.cloud { cloud::saved_key() } else { None };
        if self.saved.cloud && key.is_none() { self.has_key = false; self.error = Some("Nu pot citi cheia Deepgram. Lipește-o din nou".into()); return }
        self.store();
        let chosen: Vec<Course> = self.courses.iter().filter(|c| c.1).map(|c| c.0.clone()).collect();
        let opt = Options { folder: self.saved.folder.clone(), quality: self.saved.quality, language: self.saved.language.clone(), cloud: key };
        self.cancel = Arc::default();
        let (tx, rx) = channel();
        let cancel = self.cancel.clone();
        if self.watching {
            self.chapter.lock().unwrap().clear();
            let (course, chapter) = (self.saved.whop_course.clone(), self.chapter.clone());
            std::thread::spawn(move || job::watch(&course, &chapter, &opt, &cancel, tx));
        } else {
            let Some(source) = self.source.clone() else { return };
            std::thread::spawn(move || job::run(&*source, &chosen, &opt, &cancel, tx));
        }
        self.events = Some(rx);
        self.lines.clear();
        self.finished = None;
        self.engine.clear();
        self.only_problems = false;
        self.status = ("Pornesc".into(), 0.0);
        self.screen = Screen::Work;
    }

    fn receive(&mut self) {
        if let Some(r) = self.login.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.login = None;
            self.connected = whop::connected();
            match r {
                Ok((source, courses)) => { self.pass.clear(); self.watching = false; self.source = Some(source); self.courses = courses.into_iter().map(|c| (c, true)).collect(); self.screen = Screen::Courses }
                Err(e) => if !self.cancel.load(Ordering::Relaxed) { self.error = Some(e) },
            }
        }
        while let Some(e) = self.events.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match e {
                Event::Status(s, p) => self.status = (s, p),
                Event::Row { place, title } => self.lines.push(Line { place, title, state: State::Waiting }),
                Event::State(i, s) => if let Some(l) = self.lines.get_mut(i) { l.state = s },
                Event::Engine(e) => self.engine = e,
                Event::Finished { problems, stopped, error } => { self.finished = Some((problems, stopped, error)); self.events = None; break }
            }
        }
    }

    fn login_screen(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(self.login.is_none(), |ui| ui.horizontal(|ui| for (whop, name) in [(false, "Platformă de cursuri"), (true, "Whop")] {
            if ui.selectable_label(self.saved.whop == whop, RichText::new(name).size(16.0)).clicked() { self.saved.whop = whop; self.error = None }
        }));
        ui.add_space(8.0);
        if self.saved.whop { return self.whop_screen(ui) }
        ui.label(bold("Intră în contul tău", 26.0));
        ui.label(RichText::new("Folosește același utilizator și aceeași parolă ca pe platformă.").color(theme(ui).soft));
        ui.add_space(8.0);
        card(ui, |ui| {
            field(ui, "Adresa platformei", &mut self.saved.address, false);
            field(ui, "Utilizator sau email", &mut self.saved.user, false);
            let pass = field(ui, "Parola", &mut self.pass, true);
            ui.label(RichText::new("Parola merge doar către platformă și nu se salvează.").small().color(theme(ui).soft));
            ui.add_space(6.0);
            let ready = self.login.is_none() && !self.saved.address.trim().is_empty() && !self.saved.user.trim().is_empty() && !self.pass.is_empty();
            let enter = pass.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.horizontal(|ui| {
                if (primary(ui, ready, "Intră în cont") || (enter && ready)) && self.login.is_none() { let ctx = ui.ctx().clone(); self.sign_in(&ctx) }
                if self.login.is_some() { ui.spinner(); ui.label("Mă conectez"); }
            });
            if let Some(e) = &self.error { ui.add_space(4.0); ui.label(RichText::new(e).color(theme(ui).bad)); }
        });
    }

    fn whop_screen(&mut self, ui: &mut egui::Ui) {
        let t = theme(ui);
        ui.label(bold("Cursul tău de pe Whop", 26.0));
        card(ui, |ui| {
            ui.label(bold("Tot cursul dintr-o dată", 18.0));
            field(ui, "Linkul cursului (deschide cursul pe whop.com și copiază adresa de sus)", &mut self.saved.whop_link, false);
            if !self.connected {
                field(ui, "ID-ul aplicației tale Whop (app_…), același ca pe Android", &mut self.saved.whop_id, false);
                egui::CollapsingHeader::new("De unde iau ID-ul (o singură dată)").show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| { ui.label("1. Creează o aplicație, cu orice nume, în panoul Whop:"); if ui.link("deschide panoul").clicked() { crate::system::open(whop::DEVELOPER) } });
                    ui.horizontal_wrapped(|ui| { ui.label(format!("2. La OAuth adaugă adresa {}", whop::REDIRECT)); if ui.link("copiază").clicked() { ui.ctx().copy_text(whop::REDIRECT.into()) } });
                    ui.label("3. Tot la OAuth, la „View available scopes”, alege courses:read.");
                    ui.label("4. Copiază ID-ul care începe cu app_. Codul secret nu e necesar, nu îl da nimănui.");
                });
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let ready = self.login.is_none() && !self.saved.whop_link.trim().is_empty() && (self.connected || whop::valid_client(self.saved.whop_id.trim()));
                if primary(ui, ready, if self.connected { "Arată cursul" } else { "Conectează-te" }) { let ctx = ui.ctx().clone(); self.open_whop(&ctx) }
                if self.login.is_some() {
                    ui.spinner();
                    ui.label(if self.connected { "Citesc cursul" } else { "Confirmă în pagina deschisă în browser" });
                    if ui.button("Renunță").clicked() { self.cancel.store(true, Ordering::Relaxed) }
                } else if self.connected && ui.button("Deconectare").clicked() {
                    let id = self.saved.whop_id.trim().to_string();
                    self.connected = false;
                    self.connect(&ui.ctx().clone(), move |cancel| { Whop::new(&id).disconnect(); cancel.store(true, Ordering::Relaxed); anyhow::bail!("Deconectat") });
                }
            });
            if let Some(e) = &self.error { ui.label(RichText::new(e).color(t.bad)); }
        });
        card(ui, |ui| {
            ui.label(bold("Lecție cu lecție", 18.0));
            ui.label("Nu cere nicio configurare. Se deschide Edge sau Chrome, te conectezi la Whop și deschizi lecțiile pe rând. Aplicația salvează fiecare lecție deschisă.");
            field(ui, "Numele cursului", &mut self.saved.whop_course, false);
            ui.add_space(4.0);
            if ui.add_enabled(self.login.is_none() && !self.saved.whop_course.trim().is_empty(), egui::Button::new("Continuă")).clicked() { self.error = None; self.watching = true; self.screen = Screen::Courses }
        });
        ui.label(RichText::new("Regulile Whop limitează copierea cursurilor. Cere acordul creatorului și păstrează fișierele doar pentru tine.").small().color(t.soft));
    }

    fn course_screen(&mut self, ui: &mut egui::Ui) {
        if ui.link("Înapoi").clicked() {
            if let Some(s) = self.source.take() { std::thread::spawn(move || s.leave()); }
            self.screen = Screen::Login;
            return;
        }
        ui.label(bold(if self.watching { "Cum salvez?" } else { "Ce descarc?" }, 26.0));
        ui.label(RichText::new(if self.watching { "Fiecare lecție deschisă în browser: text, fișiere, video, sunet și transcriere." } else { "Totul e bifat: iau toate modulele, cu text, fișiere, video, sunet și transcriere." }).color(theme(ui).soft));
        ui.add_space(8.0);
        if !self.watching { card(ui, |ui| {
            let many = self.courses.len() > 6;
            egui::ScrollArea::vertical().max_height(if many { 230.0 } else { f32::INFINITY }).auto_shrink([false, true]).show(ui, |ui| for (c, on) in &mut self.courses { ui.checkbox(on, &c.title); });
        }) }
        card(ui, |ui| {
            ui.label(RichText::new("Folder").color(theme(ui).soft));
            ui.horizontal(|ui| {
                if ui.button("Schimbă").clicked() && let Some(f) = rfd::FileDialog::new().set_directory(&self.saved.folder).pick_folder() { self.saved.folder = f }
                ui.add(egui::Label::new(self.saved.folder.display().to_string()).truncate());
            });
            ui.add_space(4.0);
            ui.label(RichText::new("Transcriere").color(theme(ui).soft));
            ui.spacing_mut().interact_size.y = 24.0;
            for (cloud, quality, text) in [(true, self.saved.quality, "Pe internet: nu încarcă laptopul, gratuit în limita creditului Deepgram"), (false, Quality::Best, "Pe laptop, precisă: cere un laptop puternic"), (false, Quality::Fast, "Pe laptop, rapidă: mai multe greșeli")] {
                if ui.radio(self.saved.cloud == cloud && self.saved.quality == quality, text).clicked() { (self.saved.cloud, self.saved.quality) = (cloud, quality) }
                if cloud && self.saved.cloud { self.key_form(ui) }
            }
            ui.spacing_mut().interact_size.y = 34.0;
            ui.horizontal(|ui| {
                ui.label("Limba din video-uri");
                for (code, name) in [("ro", "Română"), ("en", "Engleză"), ("auto", "Detectează")] { ui.selectable_value(&mut self.saved.language, code.to_string(), name); }
            });
        });
        ui.add_space(4.0);
        if let Some(e) = &self.error { ui.label(RichText::new(e).color(theme(ui).bad)); }
        ui.horizontal(|ui| {
            let n = self.courses.iter().filter(|c| c.1).count();
            let voice = !self.saved.cloud || self.has_key || cloud::valid_key(&self.key);
            if self.watching { if primary(ui, voice, "Deschide browserul") { self.begin() } }
            else if primary(ui, voice && n > 0, if n == self.courses.len() { "Descarcă tot" } else { "Descarcă ce e bifat" }) { self.begin() }
            ui.label(RichText::new("Prima pornire descarcă și uneltele necesare.").small().color(theme(ui).soft));
        });
    }

    fn key_form(&mut self, ui: &mut egui::Ui) {
        let soft = theme(ui).soft;
        ui.indent("deepgram", |ui| {
            if self.has_key {
                ui.horizontal(|ui| {
                    ui.label("Cheia Deepgram e salvată pe acest laptop.");
                    if ui.link("Șterge cheia").clicked() { cloud::forget_key(); self.has_key = false }
                });
            } else {
                ui.horizontal(|ui| { ui.label("1. Fă un cont gratuit, fără card:"); if ui.link("deschide Deepgram").clicked() { crate::system::open(cloud::SIGNUP) } });
                field(ui, "2. La „API Keys” creează o cheie și lipește-o aici, o singură dată. Nu o da nimănui.", &mut self.key, true);
            }
            ui.label(RichText::new("Sunetul pleacă la Deepgram (servere din UE), cu cererea să nu fie păstrat. Cere acordul creatorului. Fără card nu poți fi taxat.").small().color(soft));
        });
    }

    fn work_screen(&mut self, ui: &mut egui::Ui) {
        let t = theme(ui);
        let total = self.lines.len();
        let ready = self.lines.iter().filter(|l| matches!(l.state, State::Done(_))).count();
        let bad = self.lines.iter().filter(|l| matches!(l.state, State::Problem(_))).count();
        let title = match &self.finished {
            Some((_, _, Some(_))) => "Nu am putut continua".to_string(),
            Some((_, true, _)) => "Oprit".into(),
            Some((0, ..)) => "Gata".into(),
            Some(_) => "Gata, cu câteva probleme".into(),
            None if self.cancel.load(Ordering::Relaxed) => "Opresc".into(),
            None if self.watching => "Salvez lecțiile pe care le deschizi".into(),
            None => "Descarc cursurile".into(),
        };
        ui.label(bold(title, 26.0));
        match &self.finished {
            Some((_, _, Some(e))) => { ui.label(RichText::new(e).color(t.bad)); }
            Some((_, true, _)) => { ui.label("Ce s-a salvat rămâne. La o nouă pornire continuă de aici."); }
            _ if total > 0 => { ui.label(format!("{ready} din {} gata{}", lessons(total), if bad > 0 { format!(", {bad} cu probleme") } else { String::new() })); }
            _ => {}
        }
        if total > 0 { bar(ui, (ready + bad) as f32 / total as f32) }
        if self.finished.is_none() && !self.status.0.is_empty() {
            ui.label(&self.status.0);
            if self.status.1 > 0.0 { bar(ui, self.status.1) }
        }
        if self.watching && self.finished.is_none() {
            let mut chapter = self.chapter.lock().unwrap();
            field(ui, "Capitolul lecțiilor pe care le deschizi acum (opțional, devine subfolder)", &mut chapter, false);
        }
        if !self.engine.is_empty() { ui.label(RichText::new(format!("Transcrierea rulează pe {}", self.engine)).small().color(t.soft)); }
        ui.horizontal(|ui| {
            if self.finished.is_none() {
                if ui.add_enabled(!self.cancel.load(Ordering::Relaxed), egui::Button::new("Oprește")).clicked() { self.cancel.store(true, Ordering::Relaxed) }
            } else {
                if primary(ui, true, "Deschide folderul") { let _ = std::process::Command::new(if cfg!(windows) { "explorer" } else { "xdg-open" }).arg(&self.saved.folder).spawn(); }
                if ui.button("Înapoi").clicked() { self.screen = Screen::Courses }
            }
            if self.finished.is_none() && ui.button("Deschide folderul").clicked() { let _ = std::process::Command::new(if cfg!(windows) { "explorer" } else { "xdg-open" }).arg(&self.saved.folder).spawn(); }
            if bad > 0 { ui.checkbox(&mut self.only_problems, "Arată doar problemele"); }
        });
        ui.add_space(4.0);
        if total == 0 { return }
        let shown: Vec<&Line> = self.lines.iter().filter(|l| !self.only_problems || matches!(l.state, State::Problem(_))).collect();
        egui::Frame::new().fill(t.card).stroke(Stroke::new(1.0, t.line)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::symmetric(16, 8)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, ROW, shown.len(), |ui, range| for i in range { row(ui, shown[i], t) });
        });
    }
}

fn row(ui: &mut egui::Ui, l: &Line, t: &Theme) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW), egui::Sense::hover());
    ui.painter().hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, t.line.gamma_multiply(0.6)));
    let split = rect.left() + rect.width() * 0.58;
    let part = |ui: &mut egui::Ui, from: f32, to: f32, align: Align, add: &mut dyn FnMut(&mut egui::Ui)| {
        let r = egui::Rect::from_min_max(egui::pos2(from, rect.top() + 5.0), egui::pos2(to, rect.bottom() - 3.0));
        let mut cell = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(Layout::top_down(align)));
        cell.spacing_mut().item_spacing.y = 0.0;
        cell.set_clip_rect(r.intersect(cell.clip_rect()));
        add(&mut cell);
    };
    part(ui, rect.left(), split - 12.0, Align::Min, &mut |ui| {
        ui.add(egui::Label::new(&l.title).truncate());
        ui.add(egui::Label::new(RichText::new(&l.place).small().color(t.soft)).truncate());
    });
    part(ui, split, rect.right(), Align::Max, &mut |ui| {
        let (text, color, p) = match &l.state {
            State::Waiting => ("Așteaptă".to_string(), t.soft, None),
            State::Working(w, p) if *p > 0.0 => (format!("{w} {:.0}%", p * 100.0), t.ink, Some(*p)),
            State::Working(w, _) => (w.clone(), t.ink, None),
            State::Done(n) if n.is_empty() => ("Gata".into(), t.accent, None),
            State::Done(n) => (format!("Gata: {n}"), t.accent, None),
            State::Problem(e) => (e.clone(), t.bad, None),
        };
        ui.add_space(if p.is_some() { 3.0 } else { 9.0 });
        ui.add(egui::Label::new(RichText::new(&text).color(color)).truncate()).on_hover_text(&text);
        if let Some(p) = p { ui.set_max_width(160.0); bar(ui, p) }
    });
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.receive();
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme(ui).back).inner_margin(Margin::symmetric(28, 24))).show(ui, |ui| {
            let wide = ui.available_width().min(860.0);
            ui.set_max_width(wide);
            // Lista de lecții are derularea ei; celelalte ecrane se derulează doar în ferestre mici.
            if let Screen::Work = self.screen { return self.work_screen(ui) }
            egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| if let Screen::Login = self.screen { self.login_screen(ui) } else { self.course_screen(ui) });
        });
        if self.login.is_some() || self.events.is_some() { ui.ctx().request_repaint_after(Duration::from_millis(200)) }
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.store();
        if let Some(s) = self.source.take() {
            let (tx, rx) = channel();
            std::thread::spawn(move || { s.leave(); let _ = tx.send(()); });
            let _ = rx.recv_timeout(Duration::from_secs(4));
        }
    }
}

pub fn start() {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("Cursuri Offline").with_inner_size([880.0, 700.0]).with_min_inner_size([560.0, 480.0]),
        ..Default::default()
    };
    if let Err(e) = eframe::run_native("Cursuri Offline", options, Box::new(|c| Ok(Box::new(App::new(&c.egui_ctx))))) {
        rfd::MessageDialog::new().set_title("Cursuri Offline").set_description(format!("Fereastra nu a pornit. Actualizează driverul plăcii video.\n\n{e}")).show();
    }
}
