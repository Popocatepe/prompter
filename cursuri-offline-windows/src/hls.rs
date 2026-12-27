//! Fluxuri video HLS (RFC 8216): bucăți în paralel, scrise direct pe disc, apoi puse într-un MP4 fără recodare.
//! Fluxurile criptate și cele live sunt refuzate.
use crate::net::Net;
use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use std::collections::HashMap;
use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use url::Url;

const THREADS: usize = 6;
const MAX_HEIGHT: u32 = 1080;

#[derive(Debug, Clone, PartialEq)]
pub struct Variant { pub uri: String, bandwidth: u64, height: u32, audio: Option<String> }
#[derive(Debug, Clone, PartialEq)]
pub struct Audio { group: String, pub uri: Option<String>, default: bool }
#[derive(Debug, Clone, PartialEq)]
struct Part { uri: String, range: Option<(u64, u64)> }
#[derive(Debug, Clone, PartialEq)]
pub struct Segment { part: Part, duration: f64, init: Option<Part>, gap: bool }
#[derive(Debug, PartialEq)]
pub enum Playlist { Master { variants: Vec<Variant>, audio: Vec<Audio> }, Media { segments: Vec<Segment>, target: u64, ended: bool } }

static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"([A-Z0-9-]+)=("[^"]*"|[^",]*)"#).unwrap());

fn attributes(line: &str) -> HashMap<&str, &str> {
    let list = line.split_once(':').map_or("", |l| l.1);
    ATTRIBUTE.captures_iter(list).map(|c| (c.get(1).unwrap().as_str(), c.get(2).unwrap().as_str().trim_matches('"'))).collect()
}

pub fn parse(text: &str, base: &str) -> Result<Playlist> {
    let base = Url::parse(base)?;
    let abs = |u: &str| base.join(u).map(String::from).context("Adresă greșită în fluxul video");
    let lines: Vec<&str> = text.trim_start_matches('\u{feff}').lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if !lines.first().is_some_and(|l| l.starts_with("#EXTM3U")) { bail!("Serverul nu a trimis un flux video") }
    if lines.iter().any(|l| (l.starts_with("#EXT-X-KEY:") || l.starts_with("#EXT-X-SESSION-KEY:")) && attributes(l).get("METHOD") != Some(&"NONE")) {
        bail!("Video protejat DRM: nu se poate salva")
    }
    if lines.iter().any(|l| l.starts_with("#EXT-X-STREAM-INF:")) {
        let (mut variants, mut audio, mut pending) = (vec![], vec![], None);
        for l in lines {
            if l.starts_with("#EXT-X-STREAM-INF:") { pending = Some(attributes(l)) }
            else if l.starts_with("#EXT-X-MEDIA:") {
                let a = attributes(l);
                if a.get("TYPE") == Some(&"AUDIO") {
                    audio.push(Audio { group: a.get("GROUP-ID").unwrap_or(&"").to_string(), uri: a.get("URI").map(|u| abs(u)).transpose()?, default: a.get("DEFAULT") == Some(&"YES") });
                }
            }
            else if !l.starts_with('#') && let Some(a) = pending.take() {
                let number = |k: &str| a.get(k).and_then(|v| v.parse().ok()).unwrap_or(0);
                let height = a.get("RESOLUTION").and_then(|r| r.split_once('x')?.1.parse().ok()).unwrap_or(0);
                variants.push(Variant { uri: abs(l)?, bandwidth: number("BANDWIDTH"), height, audio: a.get("AUDIO").map(|s| s.to_string()) });
            }
        }
        return Ok(Playlist::Master { variants, audio });
    }
    let (mut segments, mut target, mut ended, mut duration, mut gap) = (vec![], 0, false, 0.0, false);
    let (mut range, mut init, mut next) = (None, None, HashMap::<String, u64>::new());
    let mut to_range = |spec: &str, uri: &str| -> Result<(u64, u64)> {
        let (len, from) = spec.split_once('@').map_or((spec, None), |(l, f)| (l, Some(f)));
        let len: u64 = len.parse()?;
        let from = match from { Some(f) => f.parse()?, None => next.get(uri).copied().unwrap_or(0) };
        if len == 0 { bail!("Bucată goală în fluxul video") }
        next.insert(uri.into(), from + len);
        Ok((from, len))
    };
    for l in lines {
        if let Some(v) = l.strip_prefix("#EXTINF:") { duration = v.split(',').next().and_then(|d| d.parse().ok()).unwrap_or(0.0) }
        else if let Some(v) = l.strip_prefix("#EXT-X-TARGETDURATION:") { target = v.parse::<f64>().unwrap_or(0.0) as u64 }
        else if let Some(v) = l.strip_prefix("#EXT-X-BYTERANGE:") { range = Some(v) }
        else if l.starts_with("#EXT-X-MAP:") {
            let a = attributes(l);
            let uri = abs(a.get("URI").ok_or_else(|| anyhow!("Flux video incomplet"))?)?;
            init = Some(Part { range: a.get("BYTERANGE").map(|r| to_range(r, &uri)).transpose()?, uri });
        }
        else if l == "#EXT-X-DISCONTINUITY" { gap = true }
        else if l == "#EXT-X-ENDLIST" { ended = true }
        else if !l.starts_with('#') {
            let uri = abs(l)?;
            segments.push(Segment { part: Part { range: range.take().map(|r| to_range(r, &uri)).transpose()?, uri }, duration, init: init.clone(), gap: std::mem::take(&mut gap) });
        }
    }
    Ok(Playlist::Media { segments, target, ended })
}

/// Cea mai bună variantă până la 1080p; altfel cea mai mică.
fn pick(variants: &[Variant]) -> Option<&Variant> {
    let order = |v: &&Variant| (v.height, v.bandwidth);
    variants.iter().filter(|v| v.height <= MAX_HEIGHT).max_by_key(order).or_else(|| variants.iter().min_by_key(order))
}

struct Track { name: &'static str, segments: Vec<Segment>, target: u64 }

fn track(net: &Net, name: &'static str, url: &str, referer: &str, cancel: &AtomicBool) -> Result<Track> {
    let (at, text) = net.playlist(url, referer, cancel)?;
    into_track(name, parse(&text, &at)?)
}

fn into_track(name: &'static str, p: Playlist) -> Result<Track> {
    match p {
        Playlist::Media { ended: false, .. } => bail!("Transmisiune live: nu poate fi descărcată"),
        Playlist::Media { segments, target, .. } if !segments.is_empty() => Ok(Track { name, segments, target }),
        _ => bail!("Fluxul video e gol"),
    }
}

/// Playlistul de pe disc și lista bucăților lui: (bucată, nume de fișier).
fn local(t: &Track, jobs: &mut Vec<(Part, String)>) -> String {
    let mut out = format!("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{}\n#EXT-X-PLAYLIST-TYPE:VOD\n", t.target);
    let mut inits: Vec<&Part> = vec![];
    let mut current = None;
    for (i, s) in t.segments.iter().enumerate() {
        if s.gap { out.push_str("#EXT-X-DISCONTINUITY\n") }
        if s.init.as_ref() != current && let Some(p) = &s.init {
            let k = inits.iter().position(|q| *q == p).unwrap_or_else(|| { jobs.push((p.clone(), format!("{}_init{}.mp4", t.name, inits.len()))); inits.push(p); inits.len() - 1 });
            let _ = writeln!(out, "#EXT-X-MAP:URI=\"{}_init{k}.mp4\"", t.name);
        }
        current = s.init.as_ref();
        let ext = if s.init.is_some() { "m4s".into() } else { Some(crate::names::from_url(&s.part.uri).1).filter(|e| ["ts", "aac", "mp4", "m4s", "mp3"].contains(&e.as_str())).unwrap_or("ts".into()) };
        let name = format!("{}_{i:05}.{ext}", t.name);
        let _ = write!(out, "#EXTINF:{},\n{name}\n", s.duration);
        jobs.push((s.part.clone(), name));
    }
    out + "#EXT-X-ENDLIST\n"
}

/// Salvează fluxul ca MP4. Bucățile stau în `dir`, deci o întrerupere continuă de unde a rămas.
#[allow(clippy::too_many_arguments)]
pub fn download(net: &Net, ffmpeg: &Path, url: &str, referer: &str, dir: &Path, dest: &Path, cancel: &AtomicBool, progress: &(dyn Fn(f32) + Sync)) -> Result<()> {
    let (at, text) = net.playlist(url, referer, cancel)?;
    let mut bandwidth = 0;
    let tracks = match parse(&text, &at)? {
        Playlist::Master { variants, audio } => {
            let v = pick(&variants).ok_or_else(|| anyhow!("Fluxul video e gol"))?;
            bandwidth = v.bandwidth;
            let mut group: Vec<&Audio> = audio.iter().filter(|a| Some(&a.group) == v.audio.as_ref() && a.uri.is_some()).collect();
            group.sort_by_key(|a| !a.default);
            let mut t = vec![track(net, "v", &v.uri, referer, cancel)?];
            if let Some(u) = group.first().and_then(|a| a.uri.as_ref()) { t.push(track(net, "a", u, referer, cancel)?) }
            t
        }
        p => vec![into_track("v", p)?],
    };

    // Alt video sau altă calitate decât data trecută: bucățile vechi nu se mai potrivesc.
    let plan = tracks.iter().map(|t| format!("{}:{}:{:.3}", t.name, t.segments.len(), t.segments.iter().map(|s| s.duration).sum::<f64>())).collect::<Vec<_>>().join("|") + &format!("|{bandwidth}");
    if fs::read_to_string(dir.join("plan")).ok().as_deref() != Some(plan.as_str()) {
        let _ = fs::remove_dir_all(dir);
        fs::create_dir_all(dir)?;
        fs::write(dir.join("plan"), plan)?;
    }
    let mut jobs = vec![];
    for t in &tracks { fs::write(dir.join(format!("{}.m3u8", t.name)), local(t, &mut jobs))? }
    fetch_all(net, &jobs, referer, dir, cancel, progress)?;

    let out = dir.join("gata.mp4");
    let mut c = Command::new(ffmpeg);
    c.args(["-hide_banner", "-nostdin", "-v", "error", "-y"]);
    for t in &tracks { c.args(["-protocol_whitelist", "file", "-allowed_extensions", "ALL", "-i"]).arg(dir.join(format!("{}.m3u8", t.name))); }
    if tracks.len() > 1 { c.args(["-map", "0:v:0", "-map", "1:a:0"]); } else { c.args(["-map", "0:v:0?", "-map", "0:a:0?"]); }
    c.args(["-c", "copy", "-movflags", "+faststart"]).arg(&out);
    crate::tools::run(c, cancel, &mut |_| {}).context("Nu am putut crea fișierul MP4")?;
    fs::rename(&out, dest).with_context(|| format!("Nu pot scrie {}", dest.display()))?;
    let _ = fs::remove_dir_all(dir);
    Ok(())
}

fn fetch_all(net: &Net, jobs: &[(Part, String)], referer: &str, dir: &Path, cancel: &AtomicBool, progress: &(dyn Fn(f32) + Sync)) -> Result<()> {
    let missing: Vec<_> = jobs.iter().filter(|(_, n)| !dir.join(n).exists()).collect();
    let (next, done, stop) = (AtomicUsize::new(0), AtomicUsize::new(jobs.len() - missing.len()), AtomicBool::new(false));
    let failed = Mutex::new(None);
    std::thread::scope(|t| for _ in 0..THREADS.min(missing.len()) {
        t.spawn(|| while !stop.load(Ordering::Relaxed) && let Some((p, name)) = missing.get(next.fetch_add(1, Ordering::Relaxed)) {
            match net.segment(&p.uri, p.range, referer, &dir.join(name), cancel) {
                Ok(()) => progress((done.fetch_add(1, Ordering::Relaxed) + 1) as f32 / jobs.len() as f32),
                Err(e) => { stop.store(true, Ordering::Relaxed); failed.lock().unwrap().get_or_insert(e); }
            }
        });
    });
    match failed.into_inner().unwrap() { Some(e) => Err(e), None => Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    const M: &str = "https://x.ro/a/m.m3u8?t=1";

    #[test]
    fn master_with_separate_audio() {
        let Playlist::Master { variants, audio } = parse("#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"g\",NAME=\"ro, en\",DEFAULT=YES,URI=\"a.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=9,RESOLUTION=3840x2160,AUDIO=\"g\"\n4k.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=5,CODECS=\"avc1,mp4a\",RESOLUTION=1920x1080,AUDIO=\"g\"\n/b/hd.m3u8?z=2\n#EXT-X-STREAM-INF:BANDWIDTH=2,RESOLUTION=640x360\nsd.m3u8", M).unwrap() else { panic!() };
        assert_eq!(pick(&variants).unwrap(), &Variant { uri: "https://x.ro/b/hd.m3u8?z=2".into(), bandwidth: 5, height: 1080, audio: Some("g".into()) });
        assert_eq!(audio, vec![Audio { group: "g".into(), uri: Some("https://x.ro/a/a.m3u8".into()), default: true }]);
        assert_eq!(pick(&variants[..1]).unwrap().height, 2160);
    }

    #[test]
    fn byte_ranges_and_local_playlist() {
        let p = parse("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MAP:URI=\"i.mp4\",BYTERANGE=\"10@0\"\n#EXTINF:4.0,\n#EXT-X-BYTERANGE:100@10\nv.mp4\n#EXTINF:2.5,\n#EXT-X-BYTERANGE:50\nv.mp4\n#EXT-X-DISCONTINUITY\n#EXTINF:1,\nw.mp4\n#EXT-X-ENDLIST", M).unwrap();
        let t = into_track("v", p).unwrap();
        assert_eq!(t.segments.iter().map(|s| s.part.range).collect::<Vec<_>>(), vec![Some((10, 100)), Some((110, 50)), None]);
        let mut jobs = vec![];
        let l = local(&t, &mut jobs);
        assert_eq!(jobs.iter().map(|j| j.1.as_str()).collect::<Vec<_>>(), vec!["v_init0.mp4", "v_00000.m4s", "v_00001.m4s", "v_00002.m4s"]);
        assert_eq!(l.matches("#EXT-X-MAP").count(), 1);
        assert!(l.contains("#EXT-X-DISCONTINUITY\n#EXTINF:1,\nv_00002.m4s"));
    }

    #[test]
    fn refuses_protected_live_and_wrong_answers() {
        assert!(parse("#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\"\n#EXTINF:1,\na.ts", M).unwrap_err().to_string().contains("DRM"));
        assert!(parse("#EXTM3U\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:1,\na.ts", M).is_ok());
        assert!(into_track("v", parse("#EXTM3U\n#EXTINF:1,\na.ts", M).unwrap()).err().unwrap().to_string().contains("live"));
        assert!(parse("<html>", M).is_err());
    }
}
