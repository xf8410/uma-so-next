#!/usr/bin/env python3
"""Compile a single-source AI: phone TOMLs are output copies, never inputs."""
from pathlib import Path
import re
import runpy
import ci_patch24 as prev

BRIDGE = Path('src/matsuri_bridge.rs')
LIB = Path('src/lib.rs')

def once(src, old, new):
    if src.count(old) != 1:
        raise SystemExit(f'ci_patch25: expected unique anchor {old[:72]!r}, got {src.count(old)}')
    return src.replace(old, new, 1)

# Preserve the generated path constants but remove digest polling of phone files.
HELPER = '''pub fn config_digest() -> u64 { 0 }
pub fn cfg_source() -> &'static str { "embedded" }
fn publish_ai_config(dest: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::path::Path::new(dest);
    let dir = path.parent().expect("absolute config path");
    std::fs::create_dir_all(dir)?;
    let (tmp, mut f) = loop {
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = dir.join(format!(".ai-config.{}.{}.tmp", std::process::id(), seq));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let result = (|| { f.write_all(bytes)?; f.sync_all()?; drop(f); std::fs::rename(&tmp, path) })();
    if result.is_err() { let _ = std::fs::remove_file(&tmp); }
    result
}'''
LOAD = '''    for (path, bundled) in [(MATSURI_CFG_OVERRIDE, MATSURI_CFG), (DISTILLED_CFG_OVERRIDE, DISTILLED_CFG)] {
        if let Err(e) = publish_ai_config(path, bundled.as_bytes()) {
            unsafe { crate::ura_log(2, &format!("AI config export failed at {path}: {e}; still using bundled weights")); }
        }
    }
    let mut mat_cfg = MatsuriConfig::parse(MATSURI_CFG, None)
        .map_err(|e| format!("MatsuriConfig: embedded: {e:#}"))?;'''

def main():
    b = BRIDGE.read_text(encoding='utf-8')
    digest = 'pub fn config_digest() -> u64 {'
    b = once(b, prev.CONST_NEW, prev.CONST_NEW.split(digest)[0] + HELPER)
    b = once(b, prev.PARSE_NEW, LOAD)
    b = once(b, prev.DIST_NEW, prev.DIST_OLD)
    b = once(b, '"distilled":{},"last_elapsed_ms":{}', '"distilled":{},"cfg_source":"{}","cfg_digest":0,"cfg_file_digest":0,"last_elapsed_ms":{}')
    b = once(b, 'b.distilled_loaded,\n                b.last_elapsed_ms,', 'b.distilled_loaded,\n                cfg_source(),\n                b.last_elapsed_ms,')
    l = LIB.read_text(encoding='utf-8')
    # Keep the function signatures required by CI/status but compile out file discovery,
    # reload, and lookup. No direct file reads, even when the debug endpoint is polled.
    for pattern, replacement in [
        (r'const WB_OVR_PATHS: &\[&str\] = &\[.*?\n\];', 'const WB_OVR_PATHS: &[&str] = &[];'),
        (r'fn wb_override_reload\(\) \{.*?\n\}', 'fn wb_override_reload() {}'),
        (r'fn wb_override_lookup\(arg: i32\) -> Option<i32> \{.*?\n\}', 'fn wb_override_lookup(_arg: i32) -> Option<i32> { None }'),
        (r'fn wb_override_json\(\) -> String \{.*?\n\}', 'fn wb_override_json() -> String { r#"{"ok":true,"enabled":false,"source":"","candidates":0,"size":0,"applied":0,"entries":[],"reason":"weight_override.txt disabled in embedded-only build"}"#.to_owned() }'),
    ]:
        if len(re.findall(pattern, l, re.S)) != 1:
            raise SystemExit(f'ci_patch25: manual override anchor mismatch: {pattern}')
        l = re.sub(pattern, replacement, l, flags=re.S)
    for forbidden in ('read_to_string(MATSURI_CFG_OVERRIDE)', 'read_to_string(DISTILLED_CFG_OVERRIDE)', 'cfg_overlay.as_deref()'):
        if forbidden in b: raise SystemExit(f'phone config reader still present: {forbidden}')
    BRIDGE.write_text(b, encoding='utf-8')
    LIB.write_text(l, encoding='utf-8')
    print('ci_patch25: embedded-only AI; file-based manual weights disabled')
    runpy.run_path(str(Path(__file__).resolve().with_name('ci_patch26.py')), run_name='__main__')

if __name__ == '__main__':
    main()