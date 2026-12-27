//! ===== 比赛包自动上传（GUI 设置，默认关）=====
//! 接入链：GUI 输入框/开关 -> PluginConfig -> 本模块 save() 落盘
//!   /sdcard/Download/uma_so/plugin_config.json
//! so 启动 init_once() 起后台线程，每 10 秒重读配置（GUI 改动即时生效）；
//! 开关开且口令非空时扫描 races 目录，新比赛包打包 zip 入队列上传中继，
//! 成功移 upload_done/ 保留不删，失败留队列重试。原文件永不删除。
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub static URA_AUTO_UPLOAD_MARKER: [u8; 18] = *b"ura_auto_upload_v1";

const CFG_PATH: &str = "/sdcard/Download/uma_so/plugin_config.json";
const QUEUE: &str = "/sdcard/Download/uma_so/upload_queue";
const DONE: &str = "/sdcard/Download/uma_so/upload_done";
const STATE: &str = "/sdcard/Download/uma_so/upload_state.txt";
const RACE_DIRS: [&str; 2] = [
    "/sdcard/Android/data/jp.co.cygames.umamusume/files/hachimi/races",
    "/sdcard/Download/uma_so/races",
];
pub const DEFAULT_RELAY: &str = "https://uma-race-relay.1421506586.workers.dev";

static STARTED: AtomicBool = AtomicBool::new(false);
static STATUS: Mutex<String> = Mutex::new(String::new());
// GUI 与后台线程共享的内存配置：落盘失败（存储权限）时开关仍即时生效，状态行与勾选一致。
static CURRENT: Mutex<Option<UploadCfg>> = Mutex::new(None);

#[derive(Clone)]
pub struct UploadCfg {
    pub enabled: bool,
    pub relay: String,
    pub secret: String,
}

impl Default for UploadCfg {
    fn default() -> Self {
        Self { enabled: false, relay: DEFAULT_RELAY.to_string(), secret: String::new() }
    }
}

fn json_str(text: &str, key: &str) -> Option<String> {
    let pat = format!("\"{}\"", key);
    let i = text.find(&pat)? + pat.len();
    let rest = text[i..].trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some(other) => out.push(other),
                None => return None,
            },
            _ => out.push(c),
        }
    }
    None
}

fn json_bool(text: &str, key: &str) -> Option<bool> {
    let pat = format!("\"{}\"", key);
    let i = text.find(&pat)? + pat.len();
    let rest = text[i..].trim_start().strip_prefix(':')?.trim_start();
    if rest.starts_with("true") { Some(true) } else if rest.starts_with("false") { Some(false) } else { None }
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// so 启动/GUI 首帧读配置；文件不存在返回默认（关、预填中继、口令空）。
pub fn load() -> UploadCfg {
    if let Ok(g) = CURRENT.lock() {
        if let Some(c) = g.as_ref() { return c.clone(); }
    }
    let mut cfg = UploadCfg::default();
    if let Ok(text) = std::fs::read_to_string(CFG_PATH) {
        if let Some(v) = json_bool(&text, "auto_upload_enabled") { cfg.enabled = v; }
        if let Some(v) = json_str(&text, "relay_url") {
            if !v.trim().is_empty() { cfg.relay = v.trim().trim_end_matches('/').to_string(); }
        }
        if let Some(v) = json_str(&text, "relay_secret") { cfg.secret = v; }
    }
    if let Ok(mut g) = CURRENT.lock() { *g = Some(cfg.clone()); }
    cfg
}

/// GUI 改动落盘（与 PluginConfig 同文件，保留其它字段由调用方合并写入）。
pub fn save(cfg: &UploadCfg) {
    if let Ok(mut g) = CURRENT.lock() { *g = Some(cfg.clone()); }
    set_status(if cfg.enabled {
        if cfg.secret.is_empty() { "Auto Upload: on, secret empty".to_string() }
        else { "Auto Upload: on".to_string() }
    } else { "Auto Upload: off".to_string() });
    let _ = std::fs::create_dir_all("/sdcard/Download/uma_so");
    let body = format!(
        "{{\"auto_upload_enabled\":{},\"relay_url\":\"{}\",\"relay_secret\":\"{}\"}}\n",
        cfg.enabled, esc(&cfg.relay), esc(&cfg.secret)
    );
    let _ = std::fs::write(CFG_PATH, body);
}

pub fn status_line() -> String {
    let s = STATUS.lock().map(|g| g.clone()).unwrap_or_default();
    if s.is_empty() { "Auto Upload: idle".to_string() } else { s }
}

fn set_status(s: String) {
    if let Ok(mut g) = STATUS.lock() { *g = s; }
}

/// so 启动调用一次：后台线程扫描+上传，不阻塞游戏线程。
pub fn init_once() {
    if STARTED.swap(true, Ordering::SeqCst) { return; }
    std::thread::spawn(|| loop {
        let cfg = load();
        if cfg.enabled && !cfg.secret.is_empty() && cfg.relay.starts_with("https://") {
            scan_and_package();
            flush_queue(&cfg);
        } else {
            set_status(format!(
                "Auto Upload: {}",
                if cfg.enabled { "on, secret empty" } else { "off" }
            ));
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    });
}

fn seen_keys() -> Vec<String> {
    std::fs::read_to_string(STATE)
        .map(|t| t.lines().map(|l| l.to_string()).collect())
        .unwrap_or_default()
}

fn mark_seen(key: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(STATE) {
        let _ = writeln!(f, "{}", key);
    }
}

/// 扫描 races 目录：每个含 race.json 的子目录（或目录本身的 race.json+hud.jsonl）
/// 打包一个 zip 入队列。mtime 稳定（>5 秒未写）才打包，避免抓到写一半的文件。
fn scan_and_package() {
    let _ = std::fs::create_dir_all(QUEUE);
    let _ = std::fs::create_dir_all(DONE);
    let seen = seen_keys();
    for base in RACE_DIRS {
        let mut units: Vec<PathBuf> = vec![PathBuf::from(base)];
        if let Ok(rd) = std::fs::read_dir(base) {
            for e in rd.flatten() {
                if e.path().is_dir() { units.push(e.path()); }
            }
        }
        for unit in units {
            let race = unit.join("race.json");
            let Ok(meta) = std::fs::metadata(&race) else { continue };
            let mtime = meta.modified().ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs()).unwrap_or(0);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs()).unwrap_or(0);
            if now.saturating_sub(mtime) < 5 { continue; }
            let key = format!("{}|{}|{}", race.display(), meta.len(), mtime);
            if seen.iter().any(|k| k == &key) { continue; }
            let mut files = vec![("race.json".to_string(), race.clone())];
            let hud = unit.join("hud.jsonl");
            if hud.exists() { files.push(("hud.jsonl".to_string(), hud)); }
            let stamp = mtime;
            let unit_name = unit.file_name().and_then(|n| n.to_str()).unwrap_or("races")
                .chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
                .collect::<String>();
            let zip_name = format!("race-{}-{}.zip", stamp, unit_name);
            let zip_path = Path::new(QUEUE).join(&zip_name);
            if write_stored_zip(&zip_path, &files).is_ok() {
                mark_seen(&key);
                set_status(format!("Auto Upload: queued {}", zip_name));
            }
        }
    }
}

fn flush_queue(cfg: &UploadCfg) {
    let Ok(entries) = std::fs::read_dir(QUEUE) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().map(|e| e != "zip").unwrap_or(true) { continue; }
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(|s| s.to_string()) else { continue };
        let Ok(bytes) = std::fs::read(&path) else { continue };
        if bytes.is_empty() || bytes.len() > 20 * 1024 * 1024 { continue; }
        let url = format!("{}/upload?name={}", cfg.relay.trim_end_matches('/'), name);
        match ureq::post(&url).set("x-relay-secret", &cfg.secret).send_bytes(&bytes) {
            Ok(r) if (200..300).contains(&r.status()) => {
                let _ = std::fs::rename(&path, Path::new(DONE).join(&name));
                set_status(format!("Auto Upload: done {} ({})", name, r.status()));
            }
            Ok(r) => set_status(format!("Auto Upload: relay {} for {}", r.status(), name)),
            Err(e) => set_status(format!("Auto Upload: retry later ({})", e)),
        }
    }
}

// ---- stored zip（无压缩，免加依赖）----
fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn write_stored_zip(out: &Path, files: &[(String, PathBuf)]) -> std::io::Result<()> {
    use std::io::Write;
    let mut buf: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, path) in files {
        let data = std::fs::read(path)?;
        let crc = crc32(&data);
        let offset = buf.len() as u32;
        let nb = name.as_bytes();
        buf.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // stored
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&crc.to_le_bytes());
        buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(nb);
        buf.extend_from_slice(&data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0u8; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(nb);
    }
    let cd_offset = buf.len() as u32;
    buf.extend_from_slice(&central);
    buf.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&(files.len() as u16).to_le_bytes());
    buf.extend_from_slice(&(files.len() as u16).to_le_bytes());
    buf.extend_from_slice(&(central.len() as u32).to_le_bytes());
    buf.extend_from_slice(&cd_offset.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    std::fs::File::create(out)?.write_all(&buf)
}
