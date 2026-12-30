#![cfg_attr(windows, windows_subsystem = "windows")]
mod browser;
mod cloud;
mod documents;
mod slides;
mod hls;
mod job;
mod names;
mod net;
mod save;
mod site;
mod tools;
mod transcribe;
mod ui;
mod whop;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--worker") => {
            system::background();
            if let Err(e) = transcribe::worker(args.get(2).map_or("", String::as_str)) { println!("E {e:#}"); std::process::exit(1) }
        }
        Some("--consola") => { system::tie_children(); std::process::exit(console(&args[2..])) }
        Some("--whop") => { system::tie_children(); std::process::exit(console_whop(&args[2..])) }
        Some("--whop-lectii") => { system::tie_children(); std::process::exit(console_lessons(&args[2..])) }
        _ => { system::tie_children(); ui::start() }
    }
}

/// Aceeași descărcare, fără fereastră: `--consola <adresă> <utilizator> <folder> [rapid]`, cu parola din variabila CURSURI_PAROLA.
fn console(args: &[String]) -> i32 {
    let [address, user, folder, rest @ ..] = args else { eprintln!("Lipsesc argumente"); return 2 };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let login = site::start_url(address).and_then(|u| site::Site::login(u, user, &std::env::var("CURSURI_PAROLA").unwrap_or_default(), &cancel));
    let (site, courses) = match login { Ok(x) => x, Err(e) => { println!("LOGIN: {e:#}"); return 1 } };
    for c in &courses { println!("CURS {} | {}", c.title, c.url) }
    show(folder, rest, |opt, tx| job::run(&site, &courses, opt, &cancel, tx), || site.logout())
}

/// Tot cursul de pe Whop: `--whop <app_id> <link> <folder> [rapid]`.
fn console_whop(args: &[String]) -> i32 {
    let [id, link, folder, rest @ ..] = args else { eprintln!("Lipsesc argumente"); return 2 };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let w = whop::Whop::new(id);
    let login = if whop::connected() { Ok(()) } else { w.connect(&cancel, &|u| println!("DESCHIDE {u}")) };
    let courses = match login.and_then(|_| w.courses(link, &cancel)) { Ok(c) => c, Err(e) => { println!("WHOP: {e:#}"); return 1 } };
    for c in &courses { println!("CURS {}", c.title) }
    show(folder, rest, |opt, tx| job::run(&w, &courses, opt, &cancel, tx), || {})
}

/// Lecțiile deschise în browser: `--whop-lectii <curs> <capitol> <folder> [rapid]`.
fn console_lessons(args: &[String]) -> i32 {
    let [course, chapter, folder, rest @ ..] = args else { eprintln!("Lipsesc argumente"); return 2 };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let chapter = std::sync::Mutex::new(chapter.clone());
    show(folder, rest, |opt, tx| job::watch(course, &chapter, opt, &cancel, tx), || {})
}

fn show(folder: &str, rest: &[String], work: impl FnOnce(&job::Options, std::sync::mpsc::Sender<job::Event>) + Send, end: impl FnOnce()) -> i32 {
    let quality = if rest.iter().any(|r| r == "rapid") { tools::Quality::Fast } else { tools::Quality::Best };
    // „internet”: transcrie cu Deepgram, cu cheia din variabila CURSURI_DEEPGRAM sau cea salvată în fereastră.
    let cloud = if rest.iter().any(|r| r == "internet") {
        let Some(key) = std::env::var("CURSURI_DEEPGRAM").ok().or_else(cloud::saved_key) else { println!("DEEPGRAM: lipsește cheia"); return 1 };
        Some(key)
    } else { None };
    let opt = job::Options { folder: folder.into(), quality, language: "ro".into(), cloud };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|t| {
        t.spawn(|| work(&opt, tx));
        let mut code = 0;
        for e in rx {
            match e {
                job::Event::State(_, job::State::Working(..)) => {}
                job::Event::Finished { problems, ref error, .. } => { println!("{e:?}"); code = if error.is_some() { 1 } else if problems > 0 { 3 } else { 0 } }
                e => println!("{e:?}"),
            }
        }
        end();
        code
    })
}

mod system {
    use anyhow::{Result, bail};

    /// Deschide o adresă în browserul obișnuit al omului.
    pub fn open(url: &str) {
        #[cfg(windows)]
        unsafe {
            let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
            windows_sys::Win32::UI::Shell::ShellExecuteW(std::ptr::null_mut(), wide("open").as_ptr(), wide(url).as_ptr(), std::ptr::null(), std::ptr::null(), windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL);
        }
        #[cfg(not(windows))]
        { let _ = std::process::Command::new("xdg-open").arg(url).spawn(); }
    }

    /// Criptează cu contul Windows: fișierul nu poate fi citit de alt utilizator sau pe alt calculator.
    #[cfg(windows)]
    pub fn protect(data: &[u8]) -> Result<Vec<u8>> { dpapi(data, true) }
    #[cfg(windows)]
    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>> { dpapi(data, false) }

    #[cfg(windows)]
    fn dpapi(data: &[u8], lock: bool) -> Result<Vec<u8>> {
        use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        let (none, flags) = (std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN);
        unsafe {
            let ok = if lock { CryptProtectData(&input, none, none as _, none as _, none as _, flags, &mut out) } else { CryptUnprotectData(&input, std::ptr::null_mut(), none as _, none as _, none as _, flags, &mut out) };
            if ok == 0 { bail!("Windows nu a putut proteja conexiunea") }
            let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            LocalFree(out.pbData as _);
            Ok(v)
        }
    }

    /// Doar pentru testele de pe Linux.
    #[cfg(not(windows))]
    pub fn protect(data: &[u8]) -> Result<Vec<u8>> { if data.is_empty() { bail!("gol") } Ok(data.to_vec()) }
    #[cfg(not(windows))]
    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>> { protect(data) }

    /// Procesele pornite de aplicație se închid odată cu ea, chiar dacă fereastra e închisă brusc.
    pub fn tie_children() {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::{JobObjects::*, Threading::GetCurrentProcess};
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as _, size_of_val(&info) as u32) != 0 {
                AssignProcessToJobObject(job, GetCurrentProcess());
            }
        }
    }

    /// Transcrierea lasă procesorul liber pentru ce mai faci pe laptop.
    pub fn background() {
        #[cfg(windows)]
        unsafe { use windows_sys::Win32::System::Threading::*; SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS); }
    }
}
