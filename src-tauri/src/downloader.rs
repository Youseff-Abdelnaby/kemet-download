//! محرك التحميل: تحميل مباشر مع استئناف + yt-dlp للفيديو والصوت + تفكيك القوائم.
use crate::common::*;
use crate::converter;
use futures_util::StreamExt;
use reqwest::header::{CONTENT_DISPOSITION, CONTENT_RANGE, CONTENT_TYPE, RANGE, REFERER};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    fs,
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
use tokio_util::sync::CancellationToken;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";

#[derive(Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Opts {
    pub url: String,
    pub ftype: String,         // auto | video | audio | image | file
    pub quality: String,       // best | 4320 | 2160 | ... | 144
    pub container: String,     // mp4 | mkv | webm | mov
    pub codec: String,         // any | h264 | h265 | vp9 | av1
    pub audio_format: String,  // best | mp3 | m4a | aac | opus | vorbis | flac | wav
    pub audio_bitrate: String, // 0 | 320 | 256 | 192 | 128 | 96
    pub img_format: String,    // original | png | jpg | webp
    pub img_quality: u32,
    pub cookies: String,
    pub playlist: bool,
    pub folder: String,
    pub index: u32,
    pub fresh: bool,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct PlaylistEntry {
    pub url: String,
    pub title: String,
}
#[derive(Serialize, Debug)]
pub struct PlaylistInfo {
    pub title: String,
    pub entries: Vec<PlaylistEntry>,
}

pub struct Engine {
    client: reqwest::Client,
    tokens: Mutex<HashMap<u32, CancellationToken>>,
}

impl Engine {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .user_agent(UA)
            .connect_timeout(Duration::from_secs(20))
            .build()
            .expect("http client");
        Self { client, tokens: Mutex::new(HashMap::new()) }
    }

    pub fn pause(&self, id: u32) {
        if let Some(t) = self.tokens.lock().unwrap().remove(&id) {
            t.cancel();
        }
    }

    pub async fn run(&self, em: Emitter, id: u32, opts: Opts) -> Result<(), String> {
        let token = CancellationToken::new();
        self.tokens.lock().unwrap().insert(id, token.clone());
        let r = self.run_inner(&em, &opts, &token).await;
        self.tokens.lock().unwrap().remove(&id);
        r
    }

    async fn run_inner(&self, em: &Emitter, o: &Opts, token: &CancellationToken) -> Result<(), String> {
        let url = resolve_url(&o.url);
        let mut dir = downloads_dir();
        if !o.folder.trim().is_empty() {
            dir = dir.join(sanitize(&o.folder));
        }
        fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
        em(None, "جاري الفحص...".into());
        match o.ftype.as_str() {
            "video" | "audio" => match self.ytdlp(em, o, &url, &dir, token).await {
                Err(e) if e.contains("Unsupported URL") => self.direct_or_err(em, o, &url, &dir, token).await,
                r => r,
            },
            "image" | "file" => self.direct_or_err(em, o, &url, &dir, token).await,
            _ => match self.direct(em, o, &url, &dir, token).await? {
                Some(_) => Ok(()),
                None => self.ytdlp(em, o, &url, &dir, token).await,
            },
        }
    }

    async fn direct_or_err(&self, em: &Emitter, o: &Opts, url: &str, dir: &Path, token: &CancellationToken) -> Result<(), String> {
        match self.direct(em, o, url, dir, token).await? {
            Some(_) => Ok(()),
            None => Err("الرابط ده صفحة ويب مش ملف مباشر".into()),
        }
    }

    // ---------- تحميل مباشر مع استئناف ----------
    async fn direct(&self, em: &Emitter, o: &Opts, url: &str, dir: &Path, token: &CancellationToken) -> Result<Option<PathBuf>, String> {
        let part = dir.join(format!(".kemet-{:016x}.part", fnv(url)));
        if o.fresh {
            let _ = fs::remove_file(&part).await;
        }
        let mut attempt = 0;
        let r = loop {
            match self.direct_once(em, url, dir, &part, token).await {
                Ok(v) => break v,
                Err(e) if e.starts_with("net:") && attempt < 5 => {
                    attempt += 1;
                    em(None, format!("انقطع الاتصال.. إعادة المحاولة {attempt}/5"));
                    tokio::select! {
                        _ = token.cancelled() => return Err("paused".into()),
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                    }
                }
                Err(e) => return Err(e.trim_start_matches("net:").to_string()),
            }
        };
        if let Some(p) = &r {
            if o.ftype == "image" && !matches!(o.img_format.as_str(), "" | "original") {
                em(None, "جاري تحويل الصورة...".into());
                let q = if o.img_quality == 0 { 92 } else { o.img_quality };
                let np = converter::quick_image(p, &o.img_format, q).await?;
                em(Some(100.0), format!("تم الحفظ: {}", np.display()));
            }
        }
        Ok(r)
    }

    async fn direct_once(&self, em: &Emitter, url: &str, dir: &Path, part: &Path, token: &CancellationToken) -> Result<Option<PathBuf>, String> {
        let mut start = fs::metadata(part).await.map(|m| m.len()).unwrap_or(0);
        let mut req = self.client.get(url).header(REFERER, origin(url));
        if start > 0 {
            req = req.header(RANGE, format!("bytes={start}-"));
        }
        let resp = tokio::select! {
            _ = token.cancelled() => return Err("paused".into()),
            r = req.send() => r.map_err(|e| format!("net:{e}"))?,
        };
        let status = resp.status();
        let disp = resp.headers().get(CONTENT_DISPOSITION).and_then(|v| v.to_str().ok()).map(str::to_string);
        let ctype = resp.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();

        if status.as_u16() == 416 && start > 0 {
            let target = finalize(part, dir, &file_name(disp.as_deref(), url)).await?;
            em(Some(100.0), format!("تم الحفظ: {}", target.display()));
            return Ok(Some(target));
        }
        if status.is_server_error() {
            return Err(format!("net:HTTP {status}"));
        }
        if !status.is_success() {
            return Err(format!("HTTP {status}"));
        }
        if ctype.starts_with("text/html") && disp.is_none() {
            return Ok(None);
        }
        let name = file_name(disp.as_deref(), url);
        if start > 0 && status.as_u16() != 206 {
            start = 0;
        }
        let total = if status.as_u16() == 206 {
            resp.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok()).and_then(|s| s.rsplit('/').next()).and_then(|s| s.parse::<u64>().ok())
        } else {
            resp.content_length()
        };
        let mut file = if start > 0 {
            fs::OpenOptions::new().append(true).open(part).await
        } else {
            fs::File::create(part).await
        }
        .map_err(|e| e.to_string())?;

        let mut done = start;
        let mut stream = resp.bytes_stream();
        let (mut last, mut last_done, mut speed) = (Instant::now(), done, 0f64);
        loop {
            let chunk = tokio::select! {
                _ = token.cancelled() => { let _ = file.flush().await; return Err("paused".into()); }
                c = stream.next() => c,
            };
            let Some(chunk) = chunk else { break };
            let bytes = chunk.map_err(|e| format!("net:{e}"))?;
            file.write_all(&bytes).await.map_err(|e| e.to_string())?;
            done += bytes.len() as u64;
            let el = last.elapsed();
            if el >= Duration::from_millis(300) {
                let inst = (done - last_done) as f64 / el.as_secs_f64();
                speed = if speed == 0.0 { inst } else { speed * 0.7 + inst * 0.3 };
                last = Instant::now();
                last_done = done;
                let pct = total.map(|t| done as f64 * 100.0 / t as f64);
                let eta = match (total, speed > 1.0) {
                    (Some(t), true) => fmt_eta((t.saturating_sub(done) as f64 / speed) as u64),
                    _ => "--:--:--".into(),
                };
                let tot = total.map(|t| hb(t as f64)).unwrap_or_else(|| "?".into());
                em(pct, format!("{} / {} — {}/s — ETA {}", hb(done as f64), tot, hb(speed), eta));
            }
        }
        file.flush().await.map_err(|e| e.to_string())?;
        drop(file);
        if let Some(t) = total {
            if done < t {
                return Err("net:انقطع الاتصال قبل اكتمال الملف".into());
            }
        }
        let target = finalize(part, dir, &name).await?;
        em(Some(100.0), format!("تم الحفظ: {}", target.display()));
        Ok(Some(target))
    }

    // ---------- yt-dlp ----------
    async fn ytdlp(&self, em: &Emitter, o: &Opts, url: &str, dir: &Path, token: &CancellationToken) -> Result<(), String> {
        let use_cookies = matches!(o.cookies.as_str(), "chrome" | "edge" | "firefox");
        match run_ytdlp(em, o, url, dir, token, use_cookies).await {
            Err(e) if use_cookies && e.to_lowercase().contains("cookie") => {
                em(None, "تعذّر قراءة كوكيز المتصفح.. إعادة المحاولة بدون كوكيز".into());
                run_ytdlp(em, o, url, dir, token, false).await
            }
            r => r,
        }
    }

    /// يفكك رابط قائمة تشغيل لفيديوهات منفصلة.
    pub async fn expand_playlist(&self, url: &str, cookies: &str) -> Result<PlaylistInfo, String> {
        let mut a: Vec<String> = ["-J", "--flat-playlist", "--no-warnings", "--ignore-errors"].map(String::from).to_vec();
        if matches!(cookies, "chrome" | "edge" | "firefox") {
            a.extend(["--cookies-from-browser".into(), cookies.into()]);
        }
        a.extend(runtime_args());
        a.push("--".into());
        a.push(resolve_url(url));
        let mut c = Command::new(ytdlp_path());
        c.args(&a).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        #[cfg(windows)]
        c.creation_flags(0x0800_0000);
        let out = c.output().await.map_err(nf_msg)?;
        if out.stdout.is_empty() {
            let e = String::from_utf8_lossy(&out.stderr);
            return Err(e.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("تعذر قراءة القائمة").to_string());
        }
        parse_playlist(&String::from_utf8_lossy(&out.stdout))
    }

    // ---------- تحديث / تثبيت المحركات ----------
    pub async fn update_engine(&self, em: &Emitter) -> Result<String, String> {
        let dir = bin_dir();
        fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
        let ytdlp_asset = if cfg!(windows) { "yt-dlp.exe" } else if cfg!(target_os = "macos") { "yt-dlp_macos" } else { "yt-dlp" };
        let local = exe_name("yt-dlp");
        em(None, "تحميل yt-dlp...".into());
        let tmp = dir.join(format!("{local}.new"));
        self.fetch(&format!("https://github.com/yt-dlp/yt-dlp/releases/latest/download/{ytdlp_asset}"), &tmp, em).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
        }
        fs::rename(&tmp, dir.join(&local)).await.map_err(|e| e.to_string())?;
        let mut msg = vec!["yt-dlp ✓".to_string()];
        if cfg!(windows) {
            for (exe, url, wanted) in [
                ("ffmpeg", "https://github.com/yt-dlp/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-win64-gpl.zip", &["ffmpeg.exe", "ffprobe.exe"][..]),
                ("deno", "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip", &["deno.exe"][..]),
            ] {
                if dir.join(exe_name(exe)).is_file() {
                    msg.push(format!("{exe} ✓ (موجود)"));
                    continue;
                }
                em(None, format!("تحميل {exe} (مرة واحدة فقط)..."));
                let z = dir.join(format!("{exe}.zip"));
                self.fetch(url, &z, em).await?;
                let (z2, d2, w2) = (z.clone(), dir.clone(), wanted.iter().map(|s| s.to_string()).collect::<Vec<_>>());
                let n = tokio::task::spawn_blocking(move || extract_zip(&z2, &d2, &w2)).await.map_err(|e| e.to_string())??;
                let _ = std::fs::remove_file(&z);
                msg.push(format!("{exe} ✓ ({n} ملف)"));
            }
        }
        Ok(format!("✅ تم تجهيز المحركات: {}", msg.join(" ، ")))
    }

    async fn fetch(&self, url: &str, dest: &Path, em: &Emitter) -> Result<(), String> {
        let resp = self.client.get(url).send().await.map_err(|e| e.to_string())?.error_for_status().map_err(|e| e.to_string())?;
        let total = resp.content_length();
        let mut f = fs::File::create(dest).await.map_err(|e| e.to_string())?;
        let mut s = resp.bytes_stream();
        let (mut done, mut last) = (0u64, Instant::now());
        while let Some(c) = s.next().await {
            let b = c.map_err(|e| e.to_string())?;
            f.write_all(&b).await.map_err(|e| e.to_string())?;
            done += b.len() as u64;
            if last.elapsed() > Duration::from_millis(400) {
                last = Instant::now();
                em(total.map(|t| done as f64 * 100.0 / t as f64), format!("{} / {}", hb(done as f64), total.map(|t| hb(t as f64)).unwrap_or_default()));
            }
        }
        f.flush().await.map_err(|e| e.to_string())
    }
}

fn extract_zip(zip_path: &Path, dest: &Path, wanted: &[String]) -> Result<usize, String> {
    let f = std::fs::File::open(zip_path).map_err(|e| e.to_string())?;
    let mut ar = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
    let mut n = 0;
    for i in 0..ar.len() {
        let mut e = ar.by_index(i).map_err(|e| e.to_string())?;
        if e.is_dir() {
            continue;
        }
        let name = e.name().replace('\\', "/");
        let base = name.rsplit('/').next().unwrap_or("").to_string();
        if wanted.contains(&base) {
            let mut out = std::fs::File::create(dest.join(&base)).map_err(|e| e.to_string())?;
            std::io::copy(&mut e, &mut out).map_err(|e| e.to_string())?;
            n += 1;
        }
    }
    if n == 0 { Err("الملف المضغوط مفيهوش الأدوات المطلوبة".into()) } else { Ok(n) }
}

fn nf_msg(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        "محرك التحميل (yt-dlp) غير موجود — اضغط «تحديث المحركات» أولاً".into()
    } else {
        e.to_string()
    }
}

fn ytdlp_path() -> PathBuf {
    find_tool("yt-dlp", &[]).unwrap_or_else(|| PathBuf::from("yt-dlp"))
}

fn runtime_args() -> Vec<String> {
    match find_tool("deno", &[]) {
        Some(p) => vec!["--js-runtimes".into(), format!("deno:{}", p.display())],
        None => vec![],
    }
}

pub fn parse_playlist(json: &str) -> Result<PlaylistInfo, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let title = v.get("title").and_then(|t| t.as_str()).unwrap_or("").to_string();
    let Some(arr) = v.get("entries").and_then(|e| e.as_array()) else {
        return Ok(PlaylistInfo { title, entries: vec![] });
    };
    let mut entries = vec![];
    for e in arr {
        let g = |k: &str| e.get(k).and_then(|x| x.as_str()).unwrap_or("");
        let url = if g("url").starts_with("http") {
            g("url").to_string()
        } else if g("webpage_url").starts_with("http") {
            g("webpage_url").to_string()
        } else if !g("id").is_empty() && g("ie_key").to_lowercase().starts_with("youtube") {
            format!("https://www.youtube.com/watch?v={}", g("id"))
        } else {
            continue;
        };
        entries.push(PlaylistEntry { url, title: g("title").to_string() });
    }
    Ok(PlaylistInfo { title, entries })
}

pub fn ytdlp_args(o: &Opts, url: &str, dir: &Path, cookies: bool, print_file: Option<&Path>) -> Vec<String> {
    let mut a: Vec<String> = ["--newline", "--no-colors", "--windows-filenames", "--no-mtime", "--concurrent-fragments", "8", "--retries", "10", "--fragment-retries", "10"]
        .map(String::from)
        .to_vec();
    if o.fresh {
        a.extend(["--no-continue", "--force-overwrites"].map(String::from));
    } else {
        a.push("--continue".into());
    }
    a.extend(["-P".into(), dir.to_string_lossy().into_owned(), "-o".into()]);
    a.push(if o.index > 0 { format!("{:03} - %(title).150B [%(id)s].%(ext)s", o.index) } else { "%(title).150B [%(id)s].%(ext)s".into() });

    if o.ftype == "audio" {
        let af = match o.audio_format.as_str() {
            "mp3" | "m4a" | "aac" | "opus" | "vorbis" | "flac" | "wav" => o.audio_format.as_str(),
            "ogg" => "vorbis",
            _ => "best",
        };
        let lossless = matches!(af, "flac" | "wav" | "best");
        let aq = match o.audio_bitrate.trim_end_matches('K').parse::<u32>() {
            Ok(n) if n > 10 && !lossless => format!("{n}K"),
            _ => "0".into(),
        };
        a.extend(["-x", "--audio-format", af, "--audio-quality", &aq, "-f", "ba/b"].map(String::from));
    } else {
        let qn: u32 = o.quality.parse().unwrap_or(0);
        let filt = if qn > 0 { format!("[height<={qn}]") } else { String::new() };
        a.push("-f".into());
        a.push(format!("bv*{filt}+ba/b{filt}/bv*+ba/b"));
        let cont = match o.container.as_str() {
            "mkv" | "webm" | "mov" => o.container.as_str(),
            _ => "mp4",
        };
        let mut sort: Vec<&str> = vec![];
        match o.codec.as_str() {
            "h264" => sort.push("vcodec:h264"),
            "h265" => sort.push("vcodec:h265"),
            "vp9" => sort.push("vcodec:vp9"),
            "av1" => sort.push("vcodec:av01"),
            _ if cont == "mp4" && qn > 0 && qn <= 1080 => sort.extend(["vcodec:h264", "acodec:aac"]),
            _ if cont == "webm" => sort.extend(["vcodec:vp9", "acodec:opus"]),
            _ => {}
        }
        if !sort.is_empty() {
            a.extend(["-S".into(), sort.join(",")]);
        }
        a.extend(["--merge-output-format".into(), cont.into()]);
    }
    a.push(if o.playlist { "--yes-playlist" } else { "--no-playlist" }.into());
    if cookies {
        a.extend(["--cookies-from-browser".into(), o.cookies.clone()]);
    }
    a.extend(runtime_args());
    if let Some(p) = find_tool("ffmpeg", &[]).and_then(|p| p.parent().map(|x| x.to_path_buf())) {
        a.extend(["--ffmpeg-location".into(), p.to_string_lossy().into_owned()]);
    }
    if let Some(pf) = print_file {
        a.extend(["--print-to-file".into(), "after_move:%(filepath)s".into(), pf.to_string_lossy().into_owned()]);
    }
    a.push("--".into());
    a.push(url.to_string());
    a
}

async fn run_ytdlp(em: &Emitter, o: &Opts, url: &str, dir: &Path, token: &CancellationToken, cookies: bool) -> Result<(), String> {
    let pf = std::env::temp_dir().join(format!("kemet-path-{:x}-{}.txt", fnv(url), std::process::id()));
    let _ = std::fs::remove_file(&pf);
    let a = ytdlp_args(o, url, dir, cookies, Some(&pf));
    let mut cmd = Command::new(ytdlp_path());
    cmd.args(&a).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let mut child = cmd.spawn().map_err(nf_msg)?;

    let last_err = Arc::new(Mutex::new(String::new()));
    let (se, le) = (child.stderr.take().unwrap(), last_err.clone());
    let h = tokio::spawn(async move {
        let mut l = BufReader::new(se).lines();
        while let Ok(Some(line)) = l.next_line().await {
            if line.contains("ERROR") {
                *le.lock().unwrap() = line;
            }
        }
    });
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    loop {
        tokio::select! {
            _ = token.cancelled() => {
                if let Some(pid) = child.id() { kill_tree(pid); }
                let _ = child.kill().await;
                return Err("paused".into());
            }
            l = lines.next_line() => match l {
                Ok(Some(line)) => {
                    let pct = if line.starts_with("[download]") {
                        line.split_whitespace().find(|t| t.ends_with('%')).and_then(|t| t.trim_end_matches('%').parse::<f64>().ok())
                    } else { None };
                    em(pct, line.trim().to_string());
                }
                _ => break,
            }
        }
    }
    let st = child.wait().await.map_err(|e| e.to_string())?;
    let _ = h.await;
    if !st.success() {
        let e = last_err.lock().unwrap().clone();
        return Err(if e.is_empty() { format!("yt-dlp: {st}") } else { e });
    }
    // H.265 مش موجود على أغلب المواقع → نعيد الترميز فعلياً لو الناتج مش HEVC
    if o.ftype != "audio" && o.codec == "h265" {
        if let Ok(t) = std::fs::read_to_string(&pf) {
            for p in t.lines().map(|l| PathBuf::from(l.trim())).filter(|p| p.is_file()) {
                if converter::video_codec_of(&p).await.as_deref().map_or(false, |c| c != "hevc" && !c.is_empty()) {
                    em(None, "جاري إعادة الترميز إلى H.265 (ممكن ياخد وقت)...".into());
                    converter::reencode_video(em, token, &p, "h265", 23).await?;
                }
            }
        }
    }
    let _ = std::fs::remove_file(&pf);
    em(Some(100.0), "تم الحفظ في مجلد التحميلات".into());
    Ok(())
}

fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        let mut c = std::process::Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/T", "/F"]);
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        let _ = c.status();
    }
    #[cfg(not(windows))]
    let _ = pid;
}

// ---------- أدوات مساعدة ----------
fn resolve_url(raw: &str) -> String {
    if let Ok(u) = reqwest::Url::parse(raw) {
        if let Some(f) = u.fragment() {
            if f.starts_with("http://") || f.starts_with("https://") {
                return f.to_string();
            }
        }
    }
    raw.to_string()
}

fn origin(url: &str) -> String {
    reqwest::Url::parse(url).map(|u| format!("{}://{}/", u.scheme(), u.host_str().unwrap_or(""))).unwrap_or_default()
}

fn fnv(s: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn dec(s: &str) -> String {
    urlencoding::decode(s).map(|c| c.into_owned()).unwrap_or_else(|_| s.to_string())
}

fn file_name(disp: Option<&str>, url: &str) -> String {
    let mut raw: Option<String> = None;
    if let Some(d) = disp {
        let low = d.to_lowercase();
        if let Some(i) = low.find("filename*=") {
            let v = d[i + 10..].split(';').next().unwrap_or("").trim().trim_matches('"');
            raw = Some(dec(v.splitn(3, '\'').last().unwrap_or(v)));
        } else if let Some(i) = low.find("filename=") {
            raw = Some(d[i + 9..].split(';').next().unwrap_or("").trim().trim_matches('"').to_string());
        }
    }
    let raw = raw.filter(|s| !s.is_empty()).unwrap_or_else(|| {
        reqwest::Url::parse(url).ok().and_then(|u| u.path_segments().and_then(|s| s.last().map(dec))).unwrap_or_default()
    });
    let clean: String = raw.chars().map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c }).take(180).collect();
    let clean = clean.trim().trim_matches('.').to_string();
    if clean.is_empty() { "download.bin".into() } else { clean }
}

async fn finalize(part: &Path, dir: &Path, name: &str) -> Result<PathBuf, String> {
    let target = unique(dir.join(name));
    fs::rename(part, &target).await.map_err(|e| e.to_string())?;
    Ok(target)
}

fn hb(b: f64) -> String {
    let u = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (b, 0);
    while v >= 1024.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", u[i])
}

fn fmt_eta(s: u64) -> String {
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

pub fn open_dir(p: &Path) -> Result<(), String> {
    std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    let prog = if cfg!(windows) { "explorer" } else if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(prog).arg(p).spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_video_audio() {
        let d = Path::new("/tmp/x");
        let o = Opts { ftype: "video".into(), quality: "720".into(), container: "mkv".into(), codec: "av1".into(), index: 3, ..Default::default() };
        let a = ytdlp_args(&o, "https://e.com/v", d, false, None).join(" ");
        assert!(a.contains("bv*[height<=720]+ba/b[height<=720]/bv*+ba/b"), "{a}");
        assert!(a.contains("-S vcodec:av01") && a.contains("--merge-output-format mkv") && a.contains("003 - %(title)"), "{a}");
        assert!(a.ends_with("-- https://e.com/v") && a.contains("--no-playlist"), "{a}");
        let o = Opts { ftype: "audio".into(), audio_format: "mp3".into(), audio_bitrate: "320".into(), ..Default::default() };
        let a = ytdlp_args(&o, "u", d, false, None).join(" ");
        assert!(a.contains("-x --audio-format mp3 --audio-quality 320K"), "{a}");
        let o = Opts { ftype: "audio".into(), audio_format: "flac".into(), audio_bitrate: "320".into(), fresh: true, ..Default::default() };
        let a = ytdlp_args(&o, "u", d, false, None).join(" ");
        assert!(a.contains("--audio-quality 0") && a.contains("--no-continue"), "{a}");
        let o = Opts { ftype: "video".into(), quality: "1080".into(), container: "mp4".into(), codec: "any".into(), ..Default::default() };
        assert!(ytdlp_args(&o, "u", d, false, None).join(" ").contains("-S vcodec:h264,acodec:aac"));
        let o = Opts { ftype: "video".into(), quality: "best".into(), container: "mp4".into(), ..Default::default() };
        assert!(!ytdlp_args(&o, "u", d, false, None).join(" ").contains("-S "));
    }

    #[test]
    fn playlist_parse() {
        let j = r#"{"title":"P","entries":[{"id":"abc","ie_key":"Youtube","url":"https://www.youtube.com/watch?v=abc","title":"One"},{"id":"zzz","ie_key":"Youtube","title":"Two"},{"title":"bad"}]}"#;
        let p = parse_playlist(j).unwrap();
        assert_eq!(p.title, "P");
        assert_eq!(p.entries.len(), 2);
        assert_eq!(p.entries[1].url, "https://www.youtube.com/watch?v=zzz");
        assert!(parse_playlist(r#"{"title":"single"}"#).unwrap().entries.is_empty());
    }

    #[test]
    fn names() {
        assert_eq!(file_name(Some("attachment; filename=\"a b.zip\""), "https://x/y"), "a b.zip");
        assert_eq!(file_name(Some("attachment; filename*=UTF-8''%D9%85.zip"), "https://x/y"), "م.zip");
        assert_eq!(file_name(None, "https://x/dir/g%20ame.rar?x=1"), "g ame.rar");
    }

    #[tokio::test]
    async fn direct_resume() {
        // خادم بايثون بيدعم Range عشان نختبر الاستئناف الحقيقي
        let d = std::env::temp_dir().join(format!("kemet-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("srv")).unwrap();
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(d.join("srv/big.bin"), &data).unwrap();
        let script = r#"
import http.server,os,re,sys
os.chdir(sys.argv[1])
class H(http.server.SimpleHTTPRequestHandler):
    def do_GET(self):
        p=self.translate_path(self.path); b=open(p,'rb').read(); r=self.headers.get('Range'); s=0
        if r:
            s=int(re.match(r'bytes=(\d+)-',r).group(1)); self.send_response(206)
            self.send_header('Content-Range','bytes %d-%d/%d'%(s,len(b)-1,len(b)))
        else: self.send_response(200)
        self.send_header('Content-Type','application/octet-stream'); self.send_header('Content-Length',str(len(b)-s)); self.end_headers(); self.wfile.write(b[s:])
http.server.HTTPServer(('127.0.0.1',18765),H).serve_forever()
"#;
        let mut srv = std::process::Command::new("python3").args(["-c", script, d.join("srv").to_str().unwrap()]).spawn().unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        let url = "http://127.0.0.1:18765/big.bin";
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        // جزء محمّل مسبقاً (1MB) → لازم يكمل منه
        std::fs::write(out.join(format!(".kemet-{:016x}.part", fnv(url))), &data[..1_000_000]).unwrap();
        let eng = Engine::new();
        let em: Emitter = Arc::new(|_, _| {});
        let r = eng.direct(&em, &Opts { ftype: "file".into(), ..Default::default() }, url, &out, &CancellationToken::new()).await;
        let _ = srv.kill();
        let p = r.unwrap().expect("downloaded");
        assert_eq!(std::fs::read(&p).unwrap(), data, "resumed file corrupt");
        std::fs::remove_dir_all(&d).ok();
    }
}
