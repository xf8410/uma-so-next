//! url_redirect —— 请求层 URL 改写：把官方 API 地址改到本地/自建服务。
//!
//! 落点：`Cute.Http.WWWRequest.Post(string url, byte[] postData, Dictionary headers)`。
//! lib.rs 的 `post_hook_handler` 已经拿到原始 url；本模块只回答「这条 URL 要不要改写、改成什么」。
//!
//! 配置：`/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/url_redirect.json`
//!   {"enabled": false, "target": "http://127.0.0.1:8000",
//!    "hosts": ["api.games.umamusume.jp"], "prefix": "/umamusume/"}
//!   hosts 为空 = 只匹配 api.games.umamusume.jp；"*" = 任意 host；prefix 为空 = 不限路径。
//!   配置文件 mtime 变化时自动热载（2 秒节流）；解析失败保留上一次配置，不清空。
//!
//! 端点（18765）：
//!   GET  /api/redirect/status
//!   GET  /api/redirect/reload
//!   GET  /api/redirect/toggle?on=1
//!   POST /api/redirect/config   body = 上面的 JSON（整份替换）
//!
//! 纪律：默认关闭；未命中不改；改写在 hook 内 catch_unwind 隔离；任何异常都退回原 URL。

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

pub const CONFIG_PATH: &str =
    "/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/url_redirect.json";
const DEFAULT_HOST: &str = "api.games.umamusume.jp";
const RECHECK_SECS: u64 = 2;

#[derive(Clone)]
struct Config {
    enabled: bool,
    target: String,
    hosts: Vec<String>,
    prefix: String,
}

static CFG: Mutex<Config> = Mutex::new(Config {
    enabled: false,
    target: String::new(),
    hosts: Vec::new(),
    prefix: String::new(),
});
static HITS: AtomicU64 = AtomicU64::new(0);
static REWRITES: AtomicU64 = AtomicU64::new(0);
static LAST_CHECK: AtomicU64 = AtomicU64::new(0);
static LAST_MTIME: AtomicU64 = AtomicU64::new(0);
static LAST_URL: Mutex<String> = Mutex::new(String::new());
static LAST_OUT: Mutex<String> = Mutex::new(String::new());
static LAST_ERROR: Mutex<String> = Mutex::new(String::new());

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn file_mtime_ms() -> u64 {
    std::fs::metadata(CONFIG_PATH)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn default_config() -> Config {
    Config {
        enabled: false,
        target: String::new(),
        hosts: Vec::new(),
        prefix: String::new(),
    }
}

fn set_last_error(e: &str) {
    if let Ok(mut g) = LAST_ERROR.lock() {
        *g = e.to_string();
    }
}

fn parse_config(text: &str) -> Result<Config, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("json: {}", e))?;
    let enabled = v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false);
    let mut target = v
        .get("target")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    while target.ends_with('/') {
        target.pop();
    }
    let hosts = v
        .get("hosts")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();
    let prefix = v
        .get("prefix")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if enabled {
        if target.is_empty() {
            return Err("enabled=true but target is empty".to_string());
        }
        if !(target.starts_with("http://") || target.starts_with("https://")) {
            return Err("target must start with http:// or https://".to_string());
        }
    }
    Ok(Config {
        enabled,
        target,
        hosts,
        prefix,
    })
}

fn config_json(cfg: &Config) -> String {
    let hosts = cfg
        .hosts
        .iter()
        .map(|h| format!("\"{}\"", crate::json_escape(h)))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"enabled":{},"target":"{}","hosts":[{}],"prefix":"{}"}}"#,
        cfg.enabled,
        crate::json_escape(&cfg.target),
        hosts,
        crate::json_escape(&cfg.prefix)
    )
}

fn store_cfg(cfg: Config) {
    if let Ok(mut c) = CFG.lock() {
        *c = cfg;
    }
}

/// 从磁盘重读配置（启动时 / 手动 reload / 检测到 mtime 变化时调用）。
/// 文件不存在 → 恢复默认关闭；解析失败 → 保留上一次配置并记录 last_error。
fn apply_reload() {
    match std::fs::read_to_string(CONFIG_PATH) {
        Ok(text) => match parse_config(&text) {
            Ok(cfg) => {
                store_cfg(cfg);
                set_last_error("");
            }
            Err(e) => set_last_error(&e),
        },
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound {
                store_cfg(default_config());
                set_last_error("");
            } else {
                set_last_error(&format!("read: {}", e));
            }
        }
    }
    LAST_MTIME.store(file_mtime_ms(), Relaxed);
    LAST_CHECK.store(now_secs(), Relaxed);
}

/// 手动 reload 端点（启动时也调一次）。
pub fn reload() -> String {
    apply_reload();
    let cfg = match CFG.lock() {
        Ok(c) => c.clone(),
        Err(_) => default_config(),
    };
    let err = LAST_ERROR.lock().map(|g| g.clone()).unwrap_or_default();
    if err.is_empty() {
        format!(
            r#"{{"ok":true,"loaded":true,"config":{}}}"#,
            config_json(&cfg)
        )
    } else {
        format!(
            r#"{{"ok":false,"loaded":false,"error":"{}","config":{}}}"#,
            crate::json_escape(&err),
            config_json(&cfg)
        )
    }
}

fn auto_check() {
    let now = now_secs();
    if now.saturating_sub(LAST_CHECK.load(Relaxed)) < RECHECK_SECS {
        return;
    }
    LAST_CHECK.store(now, Relaxed);
    if file_mtime_ms() != LAST_MTIME.load(Relaxed) {
        apply_reload();
    }
}

/// 命中则返回改写后的 URL；未命中/关闭/异常返回 None（原 URL 放行）。
pub fn maybe_rewrite(url: &str) -> Option<String> {
    if url.is_empty() {
        return None;
    }
    auto_check();
    let cfg = match CFG.lock() {
        Ok(c) => c.clone(),
        Err(_) => return None,
    };
    if !cfg.enabled || cfg.target.is_empty() {
        return None;
    }
    let scheme_idx = url.find("://")?;
    let after = &url[scheme_idx + 3..];
    let slash = after.find('/').unwrap_or(after.len());
    let hostport = &after[..slash];
    let host = hostport
        .split(':')
        .next()
        .unwrap_or(hostport)
        .to_ascii_lowercase();
    let host_ok = if cfg.hosts.is_empty() {
        host == DEFAULT_HOST
    } else {
        cfg.hosts.iter().any(|h| h.as_str() == "*" || h.as_str() == host)
    };
    if !host_ok {
        return None;
    }
    let rest = if slash < after.len() {
        &after[slash..]
    } else {
        "/"
    };
    if !cfg.prefix.is_empty() && !rest.starts_with(&cfg.prefix) {
        return None;
    }
    HITS.fetch_add(1, Relaxed);
    let out = format!("{}{}", cfg.target, rest);
    REWRITES.fetch_add(1, Relaxed);
    if let Ok(mut g) = LAST_URL.lock() {
        *g = url.to_string();
    }
    if let Ok(mut g) = LAST_OUT.lock() {
        *g = out.clone();
    }
    Some(out)
}

pub fn status_json() -> String {
    let cfg = match CFG.lock() {
        Ok(c) => c.clone(),
        Err(_) => default_config(),
    };
    let hosts = cfg
        .hosts
        .iter()
        .map(|h| format!("\"{}\"", crate::json_escape(h)))
        .collect::<Vec<_>>()
        .join(",");
    let last_url = LAST_URL.lock().map(|g| g.clone()).unwrap_or_default();
    let last_out = LAST_OUT.lock().map(|g| g.clone()).unwrap_or_default();
    let last_err = LAST_ERROR.lock().map(|g| g.clone()).unwrap_or_default();
    format!(
        r#"{{"ok":true,"enabled":{},"target":"{}","hosts":[{}],"prefix":"{}","hits":{},"rewrites":{},"last_url":"{}","last_rewritten":"{}","last_error":"{}","config_path":"{}"}}"#,
        cfg.enabled,
        crate::json_escape(&cfg.target),
        hosts,
        crate::json_escape(&cfg.prefix),
        HITS.load(Relaxed),
        REWRITES.load(Relaxed),
        crate::json_escape(&last_url),
        crate::json_escape(&last_out),
        crate::json_escape(&last_err),
        crate::json_escape(CONFIG_PATH)
    )
}

fn persist(cfg: &Config) -> Result<(), String> {
    if let Some(parent) = std::path::Path::new(CONFIG_PATH).parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(CONFIG_PATH, config_json(cfg).as_bytes()).map_err(|e| e.to_string())
}

fn set_enabled(on: bool) -> String {
    let mut cfg = match CFG.lock() {
        Ok(c) => c.clone(),
        Err(_) => default_config(),
    };
    if on
        && !(cfg.target.starts_with("http://") || cfg.target.starts_with("https://"))
    {
        return format!(
            r#"{{"ok":false,"error":"target not configured; POST /api/redirect/config first","config":{}}}"#,
            config_json(&cfg)
        );
    }
    cfg.enabled = on;
    if let Err(e) = persist(&cfg) {
        return format!(r#"{{"ok":false,"error":"{}"}}"#, crate::json_escape(&e));
    }
    store_cfg(cfg);
    LAST_MTIME.store(file_mtime_ms(), Relaxed);
    LAST_CHECK.store(now_secs(), Relaxed);
    status_json()
}

fn set_config_body(body: &str) -> String {
    let cfg = match parse_config(body) {
        Ok(c) => c,
        Err(e) => return format!(r#"{{"ok":false,"error":"{}"}}"#, crate::json_escape(&e)),
    };
    if let Err(e) = persist(&cfg) {
        return format!(
            r#"{{"ok":false,"error":"write: {}"}}"#,
            crate::json_escape(&e)
        );
    }
    store_cfg(cfg);
    set_last_error("");
    LAST_MTIME.store(file_mtime_ms(), Relaxed);
    LAST_CHECK.store(now_secs(), Relaxed);
    status_json()
}

/// 18765 桥上的 /api/redirect/* 路由。`req` 为原始 HTTP 请求文本。
pub fn dispatch(path: &str, full_uri: &str, req: &str) -> Option<String> {
    match path {
        "/api/redirect/status" => Some(status_json()),
        "/api/redirect/reload" => Some(reload()),
        "/api/redirect/toggle" => {
            let v = crate::parse_query(full_uri, "on");
            let on = v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on");
            Some(set_enabled(on))
        }
        "/api/redirect/config" => {
            if req.starts_with("POST") {
                let start = req.find("\r\n\r\n").map(|i| i + 4).unwrap_or(req.len());
                Some(set_config_body(&req[start..]))
            } else {
                Some(status_json())
            }
        }
        _ => None,
    }
}