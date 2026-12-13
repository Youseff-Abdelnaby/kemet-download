//! أدوات مشتركة: مسارات، إعدادات، البحث عن الأدوات الخارجية.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// يرسل (نسبة مئوية اختيارية، سطر نصي) للواجهة.
pub type Emitter = Arc<dyn Fn(Option<f64>, String) + Send + Sync>;

static DL_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn app_dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("Kemet Download")
}
pub fn bin_dir() -> PathBuf {
    app_dir().join("bin")
}
pub fn default_downloads_dir() -> PathBuf {
    dirs::download_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from(".")).join("Kemet Download")
}
pub fn downloads_dir() -> PathBuf {
    DL_DIR.lock().unwrap().clone().unwrap_or_else(default_downloads_dir)
}
pub fn converted_dir() -> PathBuf {
    downloads_dir().join("Converted")
}
fn settings_path() -> PathBuf {
    app_dir().join("settings.json")
}

pub fn load_settings() {
    if let Ok(t) = std::fs::read_to_string(settings_path()) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
            if let Some(d) = v.get("downloadDir").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                *DL_DIR.lock().unwrap() = Some(PathBuf::from(d));
            }
        }
    }
}

pub fn set_downloads_dir(p: PathBuf) -> Result<(), String> {
    std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(app_dir()).map_err(|e| e.to_string())?;
    let j = serde_json::json!({ "downloadDir": p.to_string_lossy() });
    std::fs::write(settings_path(), j.to_string()).map_err(|e| e.to_string())?;
    *DL_DIR.lock().unwrap() = Some(p);
    Ok(())
}

pub fn exe_name(n: &str) -> String {
    if cfg!(windows) { format!("{n}.exe") } else { n.to_string() }
}

fn wild(pat: &str, s: &str) -> bool {
    let (p, s) = (pat.to_lowercase(), s.to_lowercase());
    let parts: Vec<&str> = p.split('*').collect();
    if parts.len() == 1 {
        return p == s;
    }
    if !s.starts_with(parts[0]) {
        return false;
    }
    let mut pos = parts[0].len();
    for mid in &parts[1..parts.len() - 1] {
        match s[pos..].find(mid) {
            Some(i) => pos += i + mid.len(),
            None => return false,
        }
    }
    let last = parts[parts.len() - 1];
    s.len() >= pos + last.len() && s[pos..].ends_with(last)
}

fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        match rest[i + 1..].find('%') {
            Some(j) => {
                out.push_str(&std::env::var(&rest[i + 1..i + 1 + j]).unwrap_or_default());
                rest = &rest[i + j + 2..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// يفتح مسار فيه %VAR% و * (مثل ProgramFiles/ImageMagick-*/magick.exe).
pub fn expand_hint(h: &str) -> Vec<PathBuf> {
    let norm = expand_env(h).replace('\\', "/");
    if norm.is_empty() {
        return vec![];
    }
    let mut cur: Vec<PathBuf> = vec![PathBuf::new()];
    for (i, part) in norm.split('/').enumerate() {
        if part.is_empty() {
            if i == 0 {
                cur = vec![PathBuf::from("/")];
            }
            continue;
        }
        let mut next = Vec::new();
        for c in &cur {
            if part.contains('*') {
                let base = if c.as_os_str().is_empty() { Path::new(".") } else { c.as_path() };
                if let Ok(rd) = std::fs::read_dir(base) {
                    for e in rd.flatten() {
                        let n = e.file_name().to_string_lossy().into_owned();
                        if wild(part, &n) {
                            next.push(c.join(n));
                        }
                    }
                }
            } else if part.ends_with(':') {
                next.push(PathBuf::from(format!("{part}\\")));
            } else {
                next.push(c.join(part));
            }
        }
        cur = next;
    }
    cur.into_iter().filter(|p| p.is_file()).collect()
}

/// يدوّر على الأداة: مجلد الأدوات، جنب البرنامج، المسارات المعروفة، ثم PATH.
pub fn find_tool(exe: &str, hints: &[String]) -> Option<PathBuf> {
    let name = exe_name(exe);
    let mut cands: Vec<PathBuf> = vec![bin_dir().join(&name)];
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
        cands.push(d.join(&name));
        cands.push(d.join("tools").join(&name));
    }
    for c in cands {
        if c.is_file() {
            return Some(c);
        }
    }
    for h in hints {
        if let Some(p) = expand_hint(h).into_iter().next() {
            return Some(p);
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(&name)).find(|p| p.is_file())
}

pub fn unique(p: PathBuf) -> PathBuf {
    if !p.exists() {
        return p;
    }
    let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = split_name(&name);
    let mut i = 1;
    loop {
        let c = p.with_file_name(format!("{stem} ({i}){ext}"));
        if !c.exists() {
            return c;
        }
        i += 1;
    }
}

/// يقسم الاسم لـ (الاسم، .الامتداد) مع دعم tar.gz وأخواتها.
pub fn split_name(name: &str) -> (String, String) {
    let low = name.to_lowercase();
    for d in [".tar.gz", ".tar.xz", ".tar.bz2"] {
        if low.ends_with(d) {
            let n = name.len() - d.len();
            return (name[..n].to_string(), name[n..].to_string());
        }
    }
    match name.rfind('.') {
        Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.to_string(), String::new()),
    }
}

pub fn sanitize(s: &str) -> String {
    let c: String = s
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c })
        .take(120)
        .collect();
    c.trim().trim_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wildcard() {
        assert!(wild("ImageMagick-*", "ImageMagick-7.1.1-Q16"));
        assert!(wild("Blender *", "Blender 4.2"));
        assert!(!wild("Blender *", "Other"));
        assert!(wild("a*b*c", "aXXbYYc"));
    }
    #[test]
    fn names() {
        assert_eq!(split_name("a.tar.gz"), ("a".into(), ".tar.gz".into()));
        assert_eq!(split_name("movie.final.mp4"), ("movie.final".into(), ".mp4".into()));
        assert_eq!(split_name("noext"), ("noext".into(), String::new()));
    }
}
