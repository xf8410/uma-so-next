//! `/debug/meta_grab` —— 自己在进程里找 il2cpp metadata 基址。
//!
//! 原理：il2cpp 把 metadata 基址存在 libil2cpp.so 的 .data/.data.rel.ro 里。
//! 扫这些 rw 段里的 8 字节指针，对每个候选地址做 header 结构校验（不依赖 magic）：
//!   [+4]  version ∈ 16..=40
//!   [+8]  首个表偏移 = header 长度，∈ 8..=8192 且 (v-8)%8==0
//!   [8..] 逐对 (offset,size) 不溢出，max_end ≤ 64MB，且整段落在某个可读映射内
//! 命中的候选会返回：地址、magic 是否标准、version、max_end、前 256 字节 hex、
//! 以及所在映射的区间与权限 —— 拿到地址后就能用 /il2cpp/read_mem 整段读出。
//!
//! 只读，不改任何内存。

use std::os::raw::c_void;

#[derive(Clone)]
struct Map {
    start: usize,
    end: usize,
    perm: String,
    path: String,
}

fn maps() -> Vec<Map> {
    let mut out = Vec::new();
    if let Ok(txt) = std::fs::read_to_string("/proc/self/maps") {
        for line in txt.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 2 {
                continue;
            }
            let rng: Vec<&str> = cols[0].split('-').collect();
            if rng.len() != 2 {
                continue;
            }
            if let (Ok(a), Ok(b)) = (
                usize::from_str_radix(rng[0], 16),
                usize::from_str_radix(rng[1], 16),
            ) {
                out.push(Map {
                    start: a,
                    end: b,
                    perm: cols[1].to_string(),
                    path: cols.get(5).unwrap_or(&"").to_string(),
                });
            }
        }
    }
    out
}

fn in_maps(ms: &[Map], addr: usize, len: usize) -> bool {
    ms.iter()
        .any(|m| m.perm.starts_with('r') && addr >= m.start && addr + len <= m.end)
}

unsafe fn rd_u32(p: usize) -> u32 {
    std::ptr::read_unaligned(p as *const u32)
}
unsafe fn rd_i32(p: usize) -> i32 {
    std::ptr::read_unaligned(p as *const i32)
}
unsafe fn rd_u64(p: usize) -> u64 {
    std::ptr::read_unaligned(p as *const u64)
}

unsafe fn check_header(ms: &[Map], base: usize) -> Option<(bool, i32, usize)> {
    if !in_maps(ms, base, 0x100) {
        return None;
    }
    let ver = rd_i32(base + 4);
    if !(16..=40).contains(&ver) {
        return None;
    }
    let first = rd_i32(base + 8);
    if first < 8 || first > 8192 || (first - 8) % 8 != 0 {
        return None;
    }
    let pairs = ((first - 8) / 8).min(31) as usize;
    if pairs < 20 {
        return None;
    }
    let mut max_end = first as usize;
    for i in 0..pairs {
        let o = rd_i32(base + 8 + i * 8);
        let s = rd_i32(base + 12 + i * 8);
        if s <= 0 {
            continue;
        }
        if o < 0 || s < 0 {
            return None;
        }
        let end = (o as usize).checked_add(s as usize)?;
        if end > 64 * 1024 * 1024 {
            return None;
        }
        if end > max_end {
            max_end = end;
        }
    }
    if !in_maps(ms, base, max_end) {
        return None;
    }
    let magic = rd_u32(base) == 0xFAB11BAF;
    Some((magic, ver, max_end))
}

fn hex(p: usize, n: usize) -> String {
    let mut s = String::with_capacity(n * 2);
    for i in 0..n {
        let b = unsafe { std::ptr::read_unaligned((p + i) as *const u8) };
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub fn run() -> String {
    let ms = maps();
    // 只扫 libil2cpp.so 的可读写段（.data / .data.rel.ro / .got）
    let targets: Vec<Map> = ms
        .iter()
        .filter(|m| m.path.contains("libil2cpp.so") && m.perm.starts_with("rw"))
        .cloned()
        .collect();
    if targets.is_empty() {
        return r#"{"ok":false,"error":"libil2cpp_rw_segments_not_found"}"#.to_string();
    }
    let scanned: usize = targets.iter().map(|m| m.end - m.start).sum();
    let mut hits = Vec::new();
    unsafe {
        for m in &targets {
            let mut a = (m.start + 7) & !7;
            while a + 8 <= m.end {
                let p = rd_u64(a) as usize;
                if p > 0x10000 && p < 0x8000_0000_0000 {
                    if let Some((magic, ver, max_end)) = check_header(&ms, p) {
                        let region = ms
                            .iter()
                            .find(|r| p >= r.start && p < r.end)
                            .map(|r| (r.start, r.end, r.perm.clone(), r.path.clone()));
                        let (rs, re, rp, rpath) = region.unwrap_or((0, 0, String::new(), String::new()));
                        hits.push(format!(
                            r#"{{"slot":"0x{:x}","base":"0x{:x}","magic_ok":{},"version":{},"max_end":{},"region":"0x{:x}-0x{:x}","perm":"{}","region_path":"{}","head256":"{}"}}"#,
                            a, p, magic, ver, max_end, rs, re,
                            rp.replace('"', ""), rpath.replace('"', ""),
                            hex(p, 256)
                        ));
                        if hits.len() >= 24 {
                            break;
                        }
                    }
                }
                a += 8;
            }
            if hits.len() >= 24 {
                break;
            }
        }
    }
    format!(
        r#"{{"ok":true,"scanned_bytes":{},"segments":{},"hits":{},"candidates":[{}]}}"#,
        scanned,
        targets.len(),
        hits.len(),
        hits.join(",")
    )
}
