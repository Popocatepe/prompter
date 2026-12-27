#![cfg_attr(windows, windows_subsystem = "windows")]
mod job;
mod names;
mod net;
mod save;
mod site;
mod tools;
mod transcribe;
mod ui;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--worker") => {
            system::background();
            if let Err(e) = transcribe::worker(args.get(2).map_or("", String::as_str)) { println!("E {e:#}"); std::process::exit(1) }
        }
        Some("--consola") => { system::tie_children(); std::process::exit(console(&args[2..])) }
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
    let quality = if rest.iter().any(|r| r == "rapid") { tools::Quality::Fast } else { tools::Quality::Best };
    let opt = job::Options { folder: folder.into(), quality, language: "ro".into() };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|t| {
        t.spawn(|| job::run(&site, &courses, &opt, &cancel, tx));
        let mut code = 0;
        for e in rx {
            match e {
                job::Event::State(_, job::State::Working(..)) => {}
                job::Event::Finished { problems, ref error, .. } => { println!("{e:?}"); code = if error.is_some() { 1 } else if problems > 0 { 3 } else { 0 } }
                e => println!("{e:?}"),
            }
        }
        site.logout();
        code
    })
}

mod system {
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
