//! محرك التحويلات: ffmpeg مدمج + أدوات خارجية من routes.json + تحويل متعدد الخطوات.
use crate::common::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
};
use tokio_util::sync::CancellationToken;

const VIDEO_OUT: &[&str] = &["mp4", "mkv", "webm", "mov", "avi", "flv", "wmv", "m4v", "ts", "mpg", "3gp", "ogv", "gif"];
const VIDEO_IN: &[&str] = &[
    "mp4", "mkv", "webm", "mov", "avi", "flv", "wmv", "m4v", "ts", "mts", "m2ts", "mpg", "3gp", "ogv", "vob", "asf", "divx", "f4v", "gif",
];
const AUDIO_OUT: &[&str] = &["mp3", "wav", "flac", "aac", "m4a", "ogg", "opus", "wma", "aiff", "ac3", "mka"];
const AUDIO_IN: &[&str] = &[
    "mp3", "wav", "flac", "aac", "m4a", "ogg", "opus", "wma", "aiff", "ac3", "mka", "mp2", "amr", "ape", "wv", "au", "caf",
];
const IMAGE_OUT: &[&str] = &["png", "jpg", "webp", "bmp", "tiff", "gif", "ico", "tga"];
const IMAGE_IN: &[&str] = &["png", "jpg", "webp", "bmp", "tiff", "gif", "ico", "tga", "avif", "jxl", "ppm", "pgm", "pnm", "dds", "exr"];
const SUB: &[&str] = &["srt", "vtt", "ass", "ssa"];
const MODEL3D: &[&str] = &[
    "glb", "gltf", "fbx", "obj", "stl", "ply", "dae", "usd", "usda", "usdc", "usdz", "abc", "blend", "3ds", "x3d", "3mf", "x", "off", "dxf", "ifc",
];
const ARCHIVE: &[&str] = &["zip", "7z", "rar", "tar", "tar.gz", "tgz", "tar.bz2", "tar.xz", "iso", "cab"];
const VECTOR: &[&str] = &["svg", "svgz", "ai", "eps", "emf", "wmf", "cdr", "ps", "vsd", "wpg"];
const DOCS: &[&str] = &[
    "pdf", "doc", "docx", "odt", "rtf", "txt", "html", "htm", "md", "markdown", "rst", "tex", "org", "wps", "xls", "xlsx", "ods", "csv", "ppt", "pptx", "odp",
];
const BOOKS: &[&str] = &["epub", "mobi", "azw3", "fb2", "lit", "cbz"];

pub fn norm_ext(e: &str) -> String {
    let e = e.trim().trim_start_matches('.').to_lowercase();
    match e.as_str() {
        "jpeg" | "jpe" | "jfif" => "jpg".into(),
        "tif" => "tiff".into(),
        "mpeg" => "mpg".into(),
        "aif" => "aiff".into(),
        "oga" => "ogg".into(),
        "mp4v" => "mp4".into(),
        "tgz" => "tar.gz".into(),
        _ => e,
    }
}

pub fn ext_of(p: &Path) -> String {
    let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    norm_ext(split_name(&name).1.as_str())
}

#[derive(Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ConvOpts {
    pub vcodec: String, // h264 | h265 | vp9 | av1 | copy
    pub crf: u32,
    pub height: u32,
    pub abitrate: u32,
    pub iq: u32,
    pub resize: u32,
}
impl ConvOpts {
    fn norm(mut self) -> Self {
        if self.vcodec.is_empty() {
            self.vcodec = "h264".into();
        }
        if self.crf == 0 {
            self.crf = 23;
        }
        if self.abitrate == 0 {
            self.abitrate = 192;
        }
        if self.iq == 0 {
            self.iq = 92;
        }
        self
    }
}

// ---------- routes.json ----------
#[derive(Deserialize, Default)]
struct RoutesFile {
    #[serde(default)]
    tools: HashMap<String, ToolDef>,
    #[serde(default)]
    nodes: HashMap<String, NodeDef>,
    #[serde(default)]
    routes: Vec<RouteDef>,
}
#[derive(Deserialize, Clone)]
pub struct ToolDef {
    #[serde(default)]
    pub name: String,
    pub exe: String,
    #[serde(default)]
    pub hints: Vec<String>,
    #[serde(default)]
    pub get: String,
}
#[derive(Deserialize, Clone)]
struct NodeDef {
    ext: String,
    label: String,
    #[serde(default)]
    group: String,
}
#[derive(Deserialize, Clone)]
struct RouteDef {
    from: Vec<String>,
    to: Vec<String>,
    tool: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    kind: String,
}

fn routes() -> &'static RoutesFile {
    static R: OnceLock<RoutesFile> = OnceLock::new();
    R.get_or_init(|| {
        let mut r: RoutesFile = serde_json::from_str(include_str!("../routes.json")).expect("routes.json");
        if let Ok(t) = std::fs::read_to_string(app_dir().join("routes.user.json")) {
            if let Ok(u) = serde_json::from_str::<RoutesFile>(&t) {
                r.tools.extend(u.tools);
                r.nodes.extend(u.nodes);
                r.routes.extend(u.routes);
            }
        }
        r
    })
}

fn tool_path(name: &str) -> Option<PathBuf> {
    match name {
        "ffmpeg" | "ffprobe" => find_tool(name, &[]),
        _ => routes().tools.get(name).and_then(|t| find_tool(&t.exe, &t.hints)),
    }
}
fn tool_display(name: &str) -> String {
    if name == "ffmpeg" {
        return "FFmpeg".into();
    }
    routes().tools.get(name).map(|t| if t.name.is_empty() { name.to_string() } else { t.name.clone() }).unwrap_or_else(|| name.to_string())
}

// ---------- الرسم البياني للتحويلات ----------
#[derive(Clone, Serialize)]
pub struct Step {
    pub from: String,
    pub to: String,
    pub tool: String,
    #[serde(skip)]
    route: Option<usize>,
}
#[derive(Serialize)]
pub struct Missing {
    pub name: String,
    pub get: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub id: String,
    pub ext: String,
    pub label: String,
    pub group: String,
    pub steps: Vec<String>,
    pub missing: Vec<Missing>,
    pub available: bool,
    #[serde(skip)]
    path: Vec<Step>,
}

fn file_ext(node: &str) -> String {
    routes().nodes.get(node).map(|n| n.ext.clone()).unwrap_or_else(|| node.to_string())
}

fn ff_targets(e: &str) -> Vec<&'static str> {
    let mut v: Vec<&'static str> = vec![];
    if VIDEO_IN.contains(&e) {
        v.extend(VIDEO_OUT);
        if e != "gif" {
            v.extend(AUDIO_OUT);
        }
        v.extend(["png", "jpg", "webp"]);
    }
    if AUDIO_IN.contains(&e) {
        v.extend(AUDIO_OUT);
    }
    if IMAGE_IN.contains(&e) {
        v.extend(IMAGE_OUT);
    }
    if SUB.contains(&e) {
        v.extend(SUB);
    }
    v.sort();
    v.dedup();
    v.retain(|x| *x != e);
    v
}

fn edges_from(node: &str) -> Vec<(String, String, Option<usize>)> {
    let mut v: Vec<(String, String, Option<usize>)> = ff_targets(node).into_iter().map(|t| (t.to_string(), "ffmpeg".to_string(), None)).collect();
    for (i, r) in routes().routes.iter().enumerate() {
        if r.from.iter().any(|f| norm_ext(f) == node) {
            for t in &r.to {
                if t != node {
                    v.push((t.clone(), r.tool.clone(), Some(i)));
                }
            }
        }
    }
    v
}

fn group_of(e: &str) -> String {
    let e = file_ext_group(e);
    let g = if e == "gif" || IMAGE_IN.contains(&e.as_str()) || IMAGE_OUT.contains(&e.as_str()) {
        "🖼️ صور"
    } else if VIDEO_IN.contains(&e.as_str()) || VIDEO_OUT.contains(&e.as_str()) {
        "🎬 فيديو"
    } else if AUDIO_IN.contains(&e.as_str()) || AUDIO_OUT.contains(&e.as_str()) {
        "🎵 صوت"
    } else if SUB.contains(&e.as_str()) {
        "💬 ترجمة"
    } else if MODEL3D.contains(&e.as_str()) {
        "🧊 3D"
    } else if VECTOR.contains(&e.as_str()) {
        "✏️ فيكتور"
    } else if BOOKS.contains(&e.as_str()) {
        "📚 كتب"
    } else if ARCHIVE.contains(&e.as_str()) {
        "🗜️ ضغط"
    } else if DOCS.contains(&e.as_str()) {
        "📄 مستندات"
    } else {
        "🖼️ صور"
    };
    g.to_string()
}
fn file_ext_group(e: &str) -> String {
    file_ext(e)
}

fn tool_ok(t: &str) -> bool {
    tool_path(t).is_some()
}

pub fn targets_for(ext: &str) -> Vec<Target> {
    let ext = norm_ext(ext);
    let mut best: HashMap<String, (u32, Vec<Step>)> = HashMap::new();
    best.insert(ext.clone(), (0, vec![]));
    for _ in 0..3 {
        let snap: Vec<(String, (u32, Vec<Step>))> = best.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (node, (c, p)) in snap {
            if p.len() >= 3 || routes().nodes.contains_key(&node) {
                continue;
            }
            for (to, tool, ri) in edges_from(&node) {
                if to == ext {
                    continue;
                }
                let nc = c + 1 + if tool_ok(&tool) { 0 } else { 50 };
                if best.get(&to).map_or(true, |b| nc < b.0) {
                    let mut np = p.clone();
                    np.push(Step { from: node.clone(), to: to.clone(), tool: tool.clone(), route: ri });
                    best.insert(to, (nc, np));
                }
            }
        }
    }
    let mut out: Vec<Target> = best
        .into_iter()
        .filter(|(k, _)| *k != ext)
        .map(|(id, (_, path))| {
            let mut missing = vec![];
            let mut seen = vec![];
            for s in &path {
                if !tool_ok(&s.tool) && !seen.contains(&s.tool) {
                    seen.push(s.tool.clone());
                    let get = routes().tools.get(&s.tool).map(|t| t.get.clone()).unwrap_or_default();
                    missing.push(Missing { name: tool_display(&s.tool), get });
                }
            }
            let node = routes().nodes.get(&id);
            Target {
                ext: file_ext(&id),
                label: node.map(|n| n.label.clone()).unwrap_or_else(|| id.to_uppercase()),
                group: node.filter(|n| !n.group.is_empty()).map(|n| n.group.clone()).unwrap_or_else(|| group_of(&id)),
                steps: path.iter().map(|s| format!("{} → {} ({})", s.from.to_uppercase(), s.to.to_uppercase(), tool_display(&s.tool))).collect(),
                available: missing.is_empty(),
                missing,
                id,
                path,
            }
        })
        .collect();
    out.sort_by(|a, b| (a.group.as_str(), a.id.as_str()).cmp(&(b.group.as_str(), b.id.as_str())));
    out
}

// ---------- أوامر ffmpeg ----------
fn s(x: impl ToString) -> String {
    x.to_string()
}

pub fn ffmpeg_args(from: &str, to: &str, o: &ConvOpts, inp: &str, out: &str) -> Vec<String> {
    let mut a: Vec<String> = ["-y", "-hide_banner", "-nostdin", "-loglevel", "error", "-progress", "pipe:1", "-nostats", "-i"].map(s).to_vec();
    a.push(inp.into());
    let ab = format!("{}k", o.abitrate);
    let from_video = VIDEO_IN.contains(&from) && from != "gif";
    if SUB.contains(&to) {
        // لا شيء إضافي
    } else if AUDIO_OUT.contains(&to) {
        a.extend(["-vn", "-map", "0:a:0", "-map_metadata", "0"].map(s));
        let c: Vec<&str> = match to {
            "mp3" => vec!["-c:a", "libmp3lame", "-b:a", &ab],
            "aac" | "m4a" => vec!["-c:a", "aac", "-b:a", &ab],
            "ogg" => vec!["-c:a", "libvorbis", "-b:a", &ab],
            "opus" => vec!["-c:a", "libopus", "-b:a", &ab],
            "wma" => vec!["-c:a", "wmav2", "-b:a", &ab],
            "ac3" => vec!["-c:a", "ac3", "-b:a", &ab],
            "wav" => vec!["-c:a", "pcm_s16le"],
            "aiff" => vec!["-c:a", "pcm_s16be"],
            _ => vec!["-c:a", "flac"],
        };
        a.extend(c.into_iter().map(s));
    } else if to == "gif" && (from_video || VIDEO_IN.contains(&from) && from != "gif") {
        let sc = if o.height > 0 { format!("-2:{}", o.height) } else { "480:-2".into() };
        a.extend(["-an", "-vf"].map(s));
        a.push(format!("fps=15,scale={sc}:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse"));
        a.extend(["-loop", "0"].map(s));
    } else if VIDEO_OUT.contains(&to) && to != "gif" {
        a.extend(["-map", "0:v:0", "-map", "0:a?"].map(s));
        let copy = o.vcodec == "copy";
        let vc = match to {
            "webm" => if o.vcodec == "av1" { "av1" } else { "vp9" },
            "wmv" => "wmv2",
            "ogv" => "theora",
            "mpg" => "mpeg2",
            _ => o.vcodec.as_str(),
        };
        let crf = o.crf.to_string();
        if copy && !matches!(to, "webm" | "wmv" | "ogv" | "mpg") {
            a.extend(["-c", "copy"].map(s));
        } else {
            let v: Vec<String> = match vc {
                "h265" => {
                    let mut v: Vec<String> = ["-c:v", "libx265", "-preset", "medium", "-crf", &crf, "-pix_fmt", "yuv420p"].map(s).to_vec();
                    if matches!(to, "mp4" | "mov" | "m4v") {
                        v.extend(["-tag:v", "hvc1"].map(s));
                    }
                    v
                }
                "vp9" => ["-c:v", "libvpx-vp9", "-crf", &crf, "-b:v", "0", "-row-mt", "1", "-pix_fmt", "yuv420p"].map(s).to_vec(),
                "av1" => ["-c:v", "libsvtav1", "-crf", &(o.crf + 7).min(63).to_string(), "-preset", "8", "-pix_fmt", "yuv420p"].map(s).to_vec(),
                "wmv2" => ["-c:v", "wmv2", "-b:v", "5M"].map(s).to_vec(),
                "theora" => ["-c:v", "libtheora", "-q:v", "7"].map(s).to_vec(),
                "mpeg2" => ["-c:v", "mpeg2video", "-q:v", "3"].map(s).to_vec(),
                _ => ["-c:v", "libx264", "-preset", "medium", "-crf", &crf, "-pix_fmt", "yuv420p"].map(s).to_vec(),
            };
            a.extend(v);
            if o.height > 0 {
                a.push("-vf".into());
                a.push(format!("scale=-2:'min({},ih)'", o.height));
            }
            let ac = match to {
                "webm" => "libopus",
                "ogv" => "libvorbis",
                "wmv" => "wmav2",
                "avi" => "libmp3lame",
                "mpg" => "mp2",
                _ => "aac",
            };
            a.extend(["-c:a", ac, "-b:a", &ab].map(s));
        }
        if matches!(to, "mp4" | "mov" | "m4v") {
            a.extend(["-movflags", "+faststart"].map(s));
        }
    } else if to == "ico" {
        let sizes = [16, 32, 48, 64, 128, 256];
        let n = sizes.len();
        let outs: String = (0..n).map(|i| format!("[a{i}]")).collect();
        let mut fc = format!(
            "[0:v]format=rgba,scale=256:256:force_original_aspect_ratio=decrease:flags=lanczos,pad=256:256:(ow-iw)/2:(oh-ih)/2:color=0x00000000,split={n}{outs}"
        );
        for (i, z) in sizes.iter().enumerate() {
            fc.push_str(&format!(";[a{i}]scale={z}:{z}:flags=lanczos[o{i}]"));
        }
        a.extend(["-filter_complex".to_string(), fc]);
        for (i, z) in sizes.iter().enumerate() {
            a.extend(["-map".to_string(), format!("[o{i}]"), format!("-c:v:{i}"), (if *z == 256 { "png" } else { "bmp" }).to_string()]);
        }
        a.extend(["-frames:v", "1"].map(s));
    } else if IMAGE_OUT.contains(&to) {
        let anim = from == "gif" && matches!(to, "webp" | "gif");
        let mut chain: Vec<String> = vec![];
        if o.resize > 0 {
            let r = o.resize;
            chain.push(format!("scale='if(gt(iw,ih),min({r},iw),-2)':'if(gt(iw,ih),-2,min({r},ih))':flags=lanczos"));
        }
        let mut vf = chain.join(",");
        if to == "jpg" {
            if !vf.is_empty() {
                vf.push(',');
            }
            vf.push_str("split=2[bg][fg];[bg]drawbox=c=white:replace=1:t=fill[bg];[bg][fg]overlay=format=auto,format=yuvj420p");
        }
        if !vf.is_empty() {
            a.extend(["-vf".to_string(), vf]);
        }
        let iq = o.iq.min(100);
        let qv = ((100 - iq) as f32 * 0.29 + 2.0).round() as u32;
        let c: Vec<String> = match to {
            "jpg" => vec!["-c:v".into(), "mjpeg".into(), "-q:v".into(), qv.to_string()],
            "webp" => vec!["-c:v".into(), "libwebp".into(), "-quality".into(), iq.to_string(), "-compression_level".into(), "6".into()],
            "bmp" => vec!["-c:v".into(), "bmp".into()],
            "tiff" => vec!["-c:v".into(), "tiff".into()],
            "tga" => vec!["-c:v".into(), "targa".into()],
            "gif" => vec!["-c:v".into(), "gif".into()],
            _ => vec!["-c:v".into(), "png".into()],
        };
        a.extend(c);
        if anim {
            a.extend(["-loop", "0"].map(s));
        } else {
            a.extend(["-frames:v", "1", "-an"].map(s));
        }
    }
    a.push(out.into());
    a
}

// ---------- التشغيل ----------
fn tail(lines: &Arc<Mutex<Vec<String>>>) -> String {
    let l = lines.lock().unwrap();
    l.iter().rev().take(3).rev().cloned().collect::<Vec<_>>().join(" | ")
}

fn base_cmd(p: &Path) -> Command {
    let mut c = Command::new(p);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000);
    c
}

async fn probe_duration(p: &str) -> Option<f64> {
    let ffp = tool_path("ffprobe")?;
    let mut c = base_cmd(&ffp);
    c.args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", p]);
    let o = c.output().await.ok()?;
    String::from_utf8_lossy(&o.stdout).trim().parse::<f64>().ok().filter(|d| *d > 0.0)
}

async fn run_ffmpeg(em: &Emitter, token: &CancellationToken, args: Vec<String>, dur: Option<f64>, base: f64, span: f64) -> Result<(), String> {
    let ff = tool_path("ffmpeg").ok_or("FFmpeg غير موجود — اضغط «تحديث المحركات» من الإعدادات")?;
    let mut child = base_cmd(&ff).args(&args).spawn().map_err(|e| e.to_string())?;
    let errs = Arc::new(Mutex::new(Vec::<String>::new()));
    let se = child.stderr.take().unwrap();
    let e2 = errs.clone();
    let h = tokio::spawn(async move {
        let mut l = BufReader::new(se).lines();
        while let Ok(Some(x)) = l.next_line().await {
            if !x.trim().is_empty() {
                e2.lock().unwrap().push(x);
            }
        }
    });
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    loop {
        tokio::select! {
            _ = token.cancelled() => { let _ = child.kill().await; return Err("cancelled".into()); }
            l = lines.next_line() => match l {
                Ok(Some(line)) => {
                    let v = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms="));
                    if let (Some(v), Some(d)) = (v, dur) {
                        if let Ok(us) = v.trim().parse::<f64>() {
                            let p = (us / 1e6 / d * 100.0).clamp(0.0, 100.0);
                            em(Some(base + span * p / 100.0), format!("{:.0}%", p));
                        }
                    }
                }
                _ => break,
            }
        }
    }
    let st = child.wait().await.map_err(|e| e.to_string())?;
    let _ = h.await;
    if st.success() { Ok(()) } else { Err(format!("ffmpeg: {}", tail(&errs))) }
}

async fn run_exec(em: &Emitter, token: &CancellationToken, prog: &Path, args: &[String]) -> Result<(), String> {
    let mut child = base_cmd(prog).args(args).spawn().map_err(|e| e.to_string())?;
    let last = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut hs = vec![];
    let so = child.stdout.take().unwrap();
    let se = child.stderr.take().unwrap();
    for r in [Box::new(so) as Box<dyn tokio::io::AsyncRead + Unpin + Send>, Box::new(se)] {
        let (l2, em2) = (last.clone(), em.clone());
        hs.push(tokio::spawn(async move {
            let mut l = BufReader::new(r).lines();
            while let Ok(Some(x)) = l.next_line().await {
                if !x.trim().is_empty() {
                    em2(None, x.trim().to_string());
                    l2.lock().unwrap().push(x);
                }
            }
        }));
    }
    let st = tokio::select! {
        _ = token.cancelled() => { let _ = child.kill().await; return Err("cancelled".into()); }
        r = child.wait() => r.map_err(|e| e.to_string())?,
    };
    for h in hs {
        let _ = h.await;
    }
    if st.success() { Ok(()) } else { Err(format!("{}: {}", prog.file_name().unwrap_or_default().to_string_lossy(), tail(&last))) }
}

fn move_file(a: &Path, b: &Path) -> Result<(), String> {
    if std::fs::rename(a, b).is_ok() {
        return Ok(());
    }
    std::fs::copy(a, b).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(a);
    Ok(())
}

const BLENDER_PY: &str = r#"
import bpy, sys, os
src, dst = sys.argv[sys.argv.index("--")+1:][:2]
se = os.path.splitext(src)[1].lower(); de = os.path.splitext(dst)[1].lower()
def first(*fns):
    last = None
    for f in fns:
        try:
            return f()
        except Exception as e:
            last = e
    raise last
o = bpy.ops
if se == ".blend":
    o.wm.open_mainfile(filepath=src)
else:
    o.wm.read_factory_settings(use_empty=True)
    imp = {
      ".obj": lambda: first(lambda: o.wm.obj_import(filepath=src), lambda: o.import_scene.obj(filepath=src)),
      ".fbx": lambda: o.import_scene.fbx(filepath=src),
      ".glb": lambda: o.import_scene.gltf(filepath=src), ".gltf": lambda: o.import_scene.gltf(filepath=src),
      ".stl": lambda: first(lambda: o.wm.stl_import(filepath=src), lambda: o.import_mesh.stl(filepath=src)),
      ".ply": lambda: first(lambda: o.wm.ply_import(filepath=src), lambda: o.import_mesh.ply(filepath=src)),
      ".dae": lambda: o.wm.collada_import(filepath=src),
      ".abc": lambda: o.wm.alembic_import(filepath=src),
    }
    for k in (".usd", ".usda", ".usdc", ".usdz"):
        imp[k] = lambda: o.wm.usd_import(filepath=src)
    imp[se]()
exp = {
  ".glb": lambda: o.export_scene.gltf(filepath=dst, export_format='GLB'),
  ".gltf": lambda: o.export_scene.gltf(filepath=dst, export_format='GLTF_EMBEDDED'),
  ".fbx": lambda: o.export_scene.fbx(filepath=dst),
  ".obj": lambda: first(lambda: o.wm.obj_export(filepath=dst), lambda: o.export_scene.obj(filepath=dst)),
  ".stl": lambda: first(lambda: o.wm.stl_export(filepath=dst), lambda: o.export_mesh.stl(filepath=dst)),
  ".ply": lambda: first(lambda: o.wm.ply_export(filepath=dst), lambda: o.export_mesh.ply(filepath=dst)),
  ".dae": lambda: o.wm.collada_export(filepath=dst),
  ".abc": lambda: o.wm.alembic_export(filepath=dst),
  ".blend": lambda: o.wm.save_as_mainfile(filepath=dst),
}
for k in (".usd", ".usda", ".usdc"):
    exp[k] = lambda: o.wm.usd_export(filepath=dst)
exp[de]()
"#;

fn tool_missing_msg(tool: &str) -> String {
    let t = routes().tools.get(tool);
    format!(
        "الأداة «{}» غير مثبتة{}",
        tool_display(tool),
        t.filter(|t| !t.get.is_empty()).map(|t| format!(" — حمّلها من: {}", t.get)).unwrap_or_default()
    )
}

#[allow(clippy::too_many_arguments)]
async fn run_step(em: &Emitter, token: &CancellationToken, st: &Step, inp: &Path, out: &Path, o: &ConvOpts, tmp: &Path, base: f64, span: f64) -> Result<(), String> {
    let inps = inp.to_string_lossy().to_string();
    let outs = out.to_string_lossy().to_string();
    if st.tool == "ffmpeg" {
        let dur = probe_duration(&inps).await;
        let args = ffmpeg_args(&st.from, &st.to, o, &inps, &outs);
        return run_ffmpeg(em, token, args, dur, base, span).await;
    }
    let r = &routes().routes[st.route.ok_or("route")?];
    let prog = tool_path(&st.tool).ok_or_else(|| tool_missing_msg(&st.tool))?;
    em(Some(base), format!("{} …", tool_display(&st.tool)));
    match r.kind.as_str() {
        "archive" => {
            let ex = tmp.join(format!("x{}", base as u32));
            std::fs::create_dir_all(&ex).map_err(|e| e.to_string())?;
            run_exec(em, token, &prog, &["-xf".into(), inps, "-C".into(), ex.to_string_lossy().into()]).await?;
            run_exec(em, token, &prog, &["-a".into(), "-cf".into(), outs, "-C".into(), ex.to_string_lossy().into(), ".".into()]).await
        }
        "blender3d" => {
            let script = tmp.join("kemet_blender.py");
            std::fs::write(&script, BLENDER_PY).map_err(|e| e.to_string())?;
            let args = ["-b", "--factory-startup", "--python"].map(s).into_iter().chain([script.to_string_lossy().to_string(), "--".into(), inps, outs]).collect::<Vec<_>>();
            run_exec(em, token, &prog, &args).await
        }
        _ => {
            let od = tmp.join(format!("o{}", base as u32));
            std::fs::create_dir_all(&od).map_err(|e| e.to_string())?;
            let q = o.iq.to_string();
            let to = file_ext(&st.to);
            let args: Vec<String> = r
                .args
                .iter()
                .map(|x| x.replace("{in}", &inps).replace("{out}", &outs).replace("{outdir}", &od.to_string_lossy()).replace("{to}", &to).replace("{q}", &q))
                .collect();
            run_exec(em, token, &prog, &args).await?;
            if !out.exists() {
                // أدوات مثل LibreOffice بتختار اسم الملف بنفسها
                let found = std::fs::read_dir(&od).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).find(|p| p.is_file());
                match found {
                    Some(f) => move_file(&f, out)?,
                    None => return Err("الأداة خلصت بس مطلعتش ملف ناتج".into()),
                }
            }
            Ok(())
        }
    }
}

/// يحوّل ملف لصيغة هدف (على خطوة أو أكتر) ويحفظه في مجلد Converted.
pub async fn convert(em: Emitter, token: CancellationToken, input: PathBuf, target: String, o: ConvOpts) -> Result<PathBuf, String> {
    let o = o.norm();
    let src = ext_of(&input);
    let t = targets_for(&src).into_iter().find(|t| t.id == target).ok_or_else(|| format!("مفيش طريق تحويل من {} إلى {}", src.to_uppercase(), target.to_uppercase()))?;
    if !t.available {
        return Err(t.missing.iter().map(|m| format!("«{}» غير مثبتة{}", m.name, if m.get.is_empty() { String::new() } else { format!(" — {}", m.get) })).collect::<Vec<_>>().join(" ، "));
    }
    if !input.is_file() {
        return Err("الملف مش موجود".into());
    }
    let dir = converted_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let name = input.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = split_name(&name).0;
    let fin = unique(dir.join(format!("{stem}.{}", t.ext)));
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!("kemet-conv-{nanos}"));
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let n = t.path.len();
    let mut cur = input.clone();
    let mut res: Result<(), String> = Ok(());
    for (i, st) in t.path.iter().enumerate() {
        let out = if i == n - 1 { fin.clone() } else { tmp.join(format!("step{i}.{}", file_ext(&st.to))) };
        if n > 1 {
            em(Some(i as f64 * 100.0 / n as f64), format!("خطوة {}/{}: {} → {}", i + 1, n, st.from.to_uppercase(), st.to.to_uppercase()));
        }
        res = run_step(&em, &token, st, &cur, &out, &o, &tmp, i as f64 * 100.0 / n as f64, 100.0 / n as f64).await;
        if res.is_err() {
            break;
        }
        cur = out;
    }
    let _ = std::fs::remove_dir_all(&tmp);
    match res {
        Ok(()) => {
            em(Some(100.0), format!("تم الحفظ: {}", fin.display()));
            Ok(fin)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&fin);
            Err(e)
        }
    }
}

/// تحويل سريع لصورة منزّلة (يستخدمه المحمّل). يحذف الأصل بعد النجاح.
pub async fn quick_image(src: &Path, fmt: &str, iq: u32) -> Result<PathBuf, String> {
    let to = norm_ext(fmt);
    let from = ext_of(src);
    if to == from || !IMAGE_OUT.contains(&to.as_str()) {
        return Ok(src.to_path_buf());
    }
    let o = ConvOpts { iq, ..Default::default() }.norm();
    let out = unique(src.with_extension(&to));
    let args = ffmpeg_args(&from, &to, &o, &src.to_string_lossy(), &out.to_string_lossy());
    let em: Emitter = Arc::new(|_, _| {});
    run_ffmpeg(&em, &CancellationToken::new(), args, None, 0.0, 100.0).await?;
    let _ = std::fs::remove_file(src);
    Ok(out)
}

/// إعادة ترميز فيديو منزّل لكودك معين (H.265 مثلاً) واستبدال الأصل.
pub async fn reencode_video(em: &Emitter, token: &CancellationToken, path: &Path, vcodec: &str, crf: u32) -> Result<(), String> {
    let ext = ext_of(path);
    let o = ConvOpts { vcodec: vcodec.into(), crf, ..Default::default() }.norm();
    let tmp = path.with_file_name(format!(".kemet-reenc.{ext}"));
    let inps = path.to_string_lossy().to_string();
    let dur = probe_duration(&inps).await;
    let args = ffmpeg_args(&ext, &ext, &o, &inps, &tmp.to_string_lossy());
    let r = run_ffmpeg(em, token, args, dur, 0.0, 100.0).await;
    match r {
        Ok(()) => move_file(&tmp, path),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

pub async fn video_codec_of(path: &Path) -> Option<String> {
    let ffp = tool_path("ffprobe")?;
    let mut c = base_cmd(&ffp);
    c.args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0"]).arg(path);
    let o = c.output().await.ok()?;
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

#[derive(Serialize)]
pub struct ToolInfo {
    pub id: String,
    pub name: String,
    pub found: bool,
    pub path: String,
    pub get: String,
    pub builtin: bool,
}

pub fn tools_status() -> Vec<ToolInfo> {
    let mut v: Vec<ToolInfo> = vec![];
    for (id, name) in [("yt-dlp", "yt-dlp (محرك التحميل)"), ("ffmpeg", "FFmpeg (صوت/فيديو/صور)"), ("ffprobe", "FFprobe"), ("deno", "Deno (يوتيوب)")] {
        let p = find_tool(id, &[]);
        v.push(ToolInfo { id: id.into(), name: name.into(), found: p.is_some(), path: p.map(|x| x.display().to_string()).unwrap_or_default(), get: String::new(), builtin: true });
    }
    let mut keys: Vec<&String> = routes().tools.keys().collect();
    keys.sort();
    for k in keys {
        let p = tool_path(k);
        v.push(ToolInfo {
            id: k.clone(),
            name: tool_display(k),
            found: p.is_some(),
            path: p.map(|x| x.display().to_string()).unwrap_or_default(),
            get: routes().tools[k].get.clone(),
            builtin: false,
        });
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ffm(args: &[&str]) {
        let st = std::process::Command::new("ffmpeg").args(["-y", "-loglevel", "error"]).args(args).status().unwrap();
        assert!(st.success());
    }
    fn streams(p: &Path) -> String {
        let o = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "stream=codec_name,width,height", "-of", "csv=p=0"])
            .arg(p)
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).to_string()
    }
    async fn conv(src: &Path, to: &str, o: ConvOpts) -> PathBuf {
        let from = ext_of(src);
        let out = src.with_file_name(format!("out-{from}.{to}"));
        let args = ffmpeg_args(&from, to, &o.norm(), &src.to_string_lossy(), &out.to_string_lossy());
        let em: Emitter = Arc::new(|_, _| {});
        run_ffmpeg(&em, &CancellationToken::new(), args, Some(1.0), 0.0, 100.0).await.unwrap_or_else(|e| panic!("{from}->{to}: {e}"));
        assert!(out.metadata().unwrap().len() > 10, "{from}->{to} empty");
        out
    }

    #[test]
    fn graph() {
        let t = targets_for("mp4");
        assert!(t.iter().any(|x| x.id == "mkv" && x.available));
        assert!(t.iter().any(|x| x.id == "mp3"));
        let t = targets_for("psd");
        assert!(t.iter().any(|x| x.id == "png"));
        assert!(t.iter().any(|x| x.id == "ico"));
        let t = targets_for("blend");
        assert!(t.iter().any(|x| x.id == "glb"));
        // متعدد الخطوات: ai → svg → (لا) ، png-nobg طرفي
        let t = targets_for("jpg");
        assert!(t.iter().any(|x| x.id == "png-nobg" && x.ext == "png"));
        assert_eq!(norm_ext("JPEG"), "jpg");
        assert_eq!(ext_of(Path::new("a/b.TAR.GZ")), "tar.gz");
    }

    #[tokio::test]
    async fn real_conversions() {
        let d = std::env::temp_dir().join(format!("kemet-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mp4 = d.join("v.mp4");
        ffm(&["-f", "lavfi", "-i", "testsrc=s=320x240:d=1:r=10", "-f", "lavfi", "-i", "sine=d=1", "-c:v", "libx264", "-c:a", "aac", "-shortest", mp4.to_str().unwrap()]);
        for to in ["mkv", "webm", "mov", "avi", "gif", "mp3", "flac", "wav", "opus", "png", "jpg"] {
            conv(&mp4, to, ConvOpts::default()).await;
        }
        let o = conv(&mp4, "mkv", ConvOpts { vcodec: "h265".into(), height: 120, ..Default::default() }).await;
        let s = streams(&o);
        assert!(s.contains("hevc") && s.contains("120"), "{s}");
        let png = d.join("a.png");
        ffm(&["-f", "lavfi", "-i", "color=c=red@0.5:s=100x60,format=rgba", "-frames:v", "1", png.to_str().unwrap()]);
        for to in ["jpg", "webp", "bmp", "tiff", "gif", "tga"] {
            conv(&png, to, ConvOpts { resize: 50, ..Default::default() }).await;
        }
        let ico = conv(&png, "ico", ConvOpts::default()).await;
        assert_eq!(streams(&ico).lines().count(), 6, "{}", streams(&ico));
        let srt = d.join("a.srt");
        std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:01,000\nhi\n").unwrap();
        conv(&srt, "vtt", ConvOpts::default()).await;
        std::fs::remove_dir_all(&d).ok();
    }
}
