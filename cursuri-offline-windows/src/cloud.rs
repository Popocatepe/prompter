//! Transcriere pe internet, cu Deepgram: doar sunetul pleacă, micșorat, către serverele lor din UE.
//! Cheia e a omului, din contul lui gratuit, și stă criptată cu contul Windows.
use crate::net::{Net, check};
use crate::tools::{self, run};
use crate::transcribe::Segment;
use crate::system;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

pub const SIGNUP: &str = "https://console.deepgram.com/signup?jump=keys";
const HOST: &str = "https://api.eu.deepgram.com";

fn vault() -> PathBuf { tools::home().join("deepgram.bin") }

pub fn saved_key() -> Option<String> { String::from_utf8(system::unprotect(&std::fs::read(vault()).ok()?).ok()?).ok() }

pub fn save_key(key: &str) -> Result<()> {
    std::fs::create_dir_all(tools::home())?;
    std::fs::write(vault(), system::protect(key.trim().as_bytes())?).context("Nu pot salva cheia Deepgram")
}

pub fn forget_key() { let _ = std::fs::remove_file(vault()); }

pub fn valid_key(key: &str) -> bool { let k = key.trim(); k.len() >= 20 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') }

/// Adresă de test, acceptată doar pe calculatorul acesta.
fn host() -> String { std::env::var("CURSURI_DEEPGRAM_TEST").ok().filter(|u| u.starts_with("http://127.0.0.1:")).unwrap_or_else(|| HOST.into()) }

pub struct Cloud { net: Net, key: String, language: String, refused: Mutex<Option<String>> }

const BAD_KEY: &str = "Cheia Deepgram nu e valabilă. Copiaz-o din nou din contul Deepgram sau alege transcrierea pe laptop";

impl Cloud {
    pub fn new(key: &str, language: &str) -> Cloud { Cloud { net: Net::new(), key: key.trim().into(), language: language.into(), refused: Mutex::default() } }

    fn auth(&self) -> String { format!("Token {}", self.key) }

    /// O cheie greșită se vede înainte de prima descărcare. Alte răspunsuri nu opresc nimic aici.
    pub fn verify(&self, cancel: &AtomicBool) -> Result<()> {
        let (status, ..) = self.net.request(&format!("{}/v1/auth/token", host()), &[("Authorization", &self.auth())], None, cancel).context("Nu mă pot conecta la Deepgram")?;
        if status == 401 { bail!(BAD_KEY) }
        Ok(())
    }

    pub fn run(&self, ffmpeg: &Path, audio: &Path, temp: &Path, cancel: &AtomicBool) -> Result<Vec<Segment>> {
        // După o cheie refuzată sau un credit terminat, restul video-urilor nu se mai trimit degeaba.
        if let Some(why) = &*self.refused.lock().unwrap() { bail!("{why}") }
        // Mono: se trimite repede, iar un fișier stereo poate consuma dublu din credit.
        let mut c = Command::new(ffmpeg);
        c.args(["-hide_banner", "-nostdin", "-v", "error", "-y", "-i"]).arg(audio).args(["-map", "0:a:0", "-vn", "-ac", "1", "-c:a", "libopus", "-b:a", "32k"]).arg(temp);
        let body = run(c, cancel, &mut |_| {}).context("Nu am putut pregăti sunetul").and_then(|_| Ok(std::fs::read(temp)?));
        let _ = std::fs::remove_file(temp);
        let language = if self.language == "auto" { "detect_language=true".into() } else { format!("language={}", self.language) };
        // mip_opt_out: sunetul nu e păstrat și nu e folosit la antrenare.
        let url = format!("{}/v1/listen?model=nova-3&smart_format=true&punctuate=true&mip_opt_out=true&{language}", host());
        let (status, text) = self.net.upload(&url, &self.auth(), "audio/ogg", body?, cancel)?;
        check(cancel)?;
        let why = match status {
            200 => return segments(&text),
            401 => BAD_KEY,
            402 => "Creditul gratuit Deepgram s-a terminat. Alege transcrierea pe laptop pentru ce a rămas",
            403 => "Cheia Deepgram nu are drept de transcriere. Creează una nouă, cu rolul Member",
            s => bail!("Deepgram a răspuns cu codul {s}{}", reason(&text)),
        };
        *self.refused.lock().unwrap() = Some(why.into());
        bail!("{why}")
    }
}

fn reason(text: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    ["err_msg", "message"].iter().find_map(|k| v[k].as_str()).map(|m| format!(" ({})", m.chars().take(160).collect::<String>())).unwrap_or_default()
}

#[derive(Deserialize)]
struct Reply { results: Results }
#[derive(Deserialize)]
struct Results { channels: Vec<Channel> }
#[derive(Deserialize)]
struct Channel { alternatives: Vec<Alternative> }
#[derive(Deserialize)]
struct Alternative { #[serde(default)] words: Vec<Word> }
#[derive(Deserialize)]
struct Word { word: String, start: f32, end: f32, punctuated_word: Option<String> }

/// Cuvintele cu minutul lor devin propoziții, ca la transcrierea locală.
fn segments(json: &str) -> Result<Vec<Segment>> {
    let r: Reply = serde_json::from_str(json).context("Răspuns neașteptat de la Deepgram")?;
    let words = r.results.channels.into_iter().next().and_then(|c| c.alternatives.into_iter().next()).map(|a| a.words).unwrap_or_default();
    let mut out: Vec<Segment> = vec![];
    for w in words {
        let text = w.punctuated_word.unwrap_or(w.word);
        match out.last_mut() {
            Some(s) if w.start - s.t1 < 1.5 && s.text.len() < 300 && !s.text.ends_with(['.', '!', '?', '…']) => { s.text.push(' '); s.text.push_str(&text); s.t1 = w.end }
            _ => out.push(Segment { t0: w.start, t1: w.end, text }),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_become_sentences() {
        let w = |t: &str, a: f32| format!(r#"{{"word":"x","start":{a},"end":{},"confidence":0.9,"punctuated_word":"{t}"}}"#, a + 0.4);
        let json = format!(r#"{{"metadata":{{}},"results":{{"channels":[{{"alternatives":[{{"transcript":"","words":[{}]}}]}}]}}}}"#, [w("Bună", 0.0), w("ziua!", 0.5), w("Azi", 1.0), w("vorbim", 1.5), w("târziu", 9.0)].join(","));
        let s = segments(&json).unwrap();
        assert_eq!(s.iter().map(|s| (s.t0, s.text.as_str())).collect::<Vec<_>>(), vec![(0.0, "Bună ziua!"), (1.0, "Azi vorbim"), (9.0, "târziu")]);
        assert!(segments(r#"{"results":{"channels":[{"alternatives":[{"transcript":""}]}]}}"#).unwrap().is_empty());
        assert!(segments("{}").is_err());
    }

    #[test]
    fn keys() {
        assert!(valid_key(" 0123456789abcdef0123456789abcdef01234567 "));
        assert!(!valid_key("parola mea"));
        assert_eq!(reason(r#"{"err_msg":"Bad"}"#), " (Bad)");
        assert_eq!(reason("nimic"), "");
    }
}
