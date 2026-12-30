//! Nume de fișiere acceptate de Windows, destul de scurte pentru limita de 260 de caractere.
use std::path::{Path, PathBuf};

pub fn clean(name: &str, max: usize) -> String {
    let swapped: String = name.replace(": ", " - ").chars().map(|c| match c {
        ':' | '|' | '/' | '\\' => '-',
        '"' | '„' | '”' | '“' => '\'',
        '<' | '>' | '?' | '*' => ' ',
        c if c.is_control() => ' ',
        c => c,
    }).collect();
    let joined = swapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = joined.chars().take(max).collect();
    if out.chars().count() < joined.chars().count()
        && let Some(cut) = out.rfind(' ').filter(|c| *c > out.len() / 2) { out.truncate(cut) }
    let out = out.trim_matches(|c: char| c == '.' || c == ' ' || c == '-').to_string();
    let base = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4 && (base.starts_with("COM") || base.starts_with("LPT")) && base.ends_with(|c: char| c.is_ascii_digit()));
    if out.is_empty() { "Fără titlu".into() } else if reserved { format!("{out}_") } else { out }
}

/// Aceleași nume ca în aplicația Android, ca un folder copiat de pe tabletă să fie recunoscut. `max` e în octeți.
pub fn whop(raw: &str, fallback: &str, max: usize) -> String {
    let ends = |c: char| c == ' ' || c == '.';
    let swapped: String = raw.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { ' ' } else { c }).collect();
    let joined = swapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = joined.trim_matches(ends);
    let mut n = s.len().min(max);
    while !s.is_char_boundary(n) { n -= 1 }
    let s = s[..n].trim_matches(ends);
    if s.is_empty() { fallback.into() } else { s.into() }
}

/// `01 - Titlu`, cu destule cifre cât să se sorteze corect.
pub fn numbered(index: usize, count: usize, title: &str, max: usize) -> String {
    let width = count.to_string().len().max(2);
    format!("{index:0width$} - {}", clean(title, max))
}

pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    s.into()
}

/// Numele fișierului din adresă: (fără extensie, extensie cu litere mici).
pub fn from_url(url: &str) -> (String, String) {
    let last = url::Url::parse(url).ok()
        .and_then(|u| u.path_segments()?.next_back().map(str::to_string)).unwrap_or_default();
    let last = url::form_urlencoded::parse(format!("x={}", last.replace('+', "%2B")).as_bytes()).next().map(|p| p.1.into_owned()).unwrap_or(last);
    match last.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && (1..=5).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()) =>
            (stem.to_string(), ext.to_ascii_lowercase()),
        _ => (last, String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_names() {
        assert_eq!(clean("Modulul 2: Negociere/Contracte", 50), "Modulul 2 - Negociere-Contracte");
        assert_eq!(clean("Cine ești? <tu> „azi”.. ", 50), "Cine ești tu 'azi'");
        assert_eq!(clean(" ... ", 50), "Fără titlu");
        assert_eq!(clean("con", 50), "con_");
        assert_eq!(clean("unu doi trei patru", 12), "unu doi");
        assert_eq!(clean(&"ș".repeat(80), 60).chars().count(), 60);
        assert_eq!(numbered(3, 9, "A", 50), "03 - A");
        assert_eq!(numbered(3, 120, "A", 50), "003 - A");
    }

    #[test]
    fn names_from_android() {
        assert_eq!(whop(" a/b:c?. ", "x", 100), "a b c");
        assert_eq!(whop("Lecția\n1", "x", 100), "Lecția 1");
        assert_eq!(whop("///", "x", 100), "x");
        assert!(whop(&"ș".repeat(300), "x", 99).len() <= 99);
    }

    #[test]
    fn url_names() {
        assert_eq!(from_url("https://x.ro/a/Fi%C8%99a%20de%20lucru.PDF?v=1"), ("Fișa de lucru".into(), "pdf".into()));
        assert_eq!(from_url("https://x.ro/a+b.mp4"), ("a+b".into(), "mp4".into()));
        assert_eq!(from_url("https://x.ro/embed/abc"), ("abc".into(), "".into()));
    }
}
