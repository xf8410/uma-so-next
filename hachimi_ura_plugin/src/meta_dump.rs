//! 运行时全量抠 `global-metadata.dat`（不给扫描设预算）。
//!
//! 为什么单独写：插件自带的 `/debug/mem_scan_hex`、`/debug/global_metadata_probe`
//! 有 256MB 预算且跳过大映射，扫不到真正的 metadata 缓冲。这里遍历
//! `/proc/self/maps` 里所有可读、非可执行区间，按 `AF 1B B1 FA` 找头，
//! 用头里的 (offset,size) 对算出总长，整段读出来写盘。
//!
//! 产物：`/sdcard/Android/media/<pkg>/hachimi/global-metadata.dat`
//!       `/sdcard/Android/media/<pkg>/hachimi/meta_scan_report.txt`

use std::io::{Read, Seek, SeekFrom};

const MAGIC: [u8; 4] = [0xaf, 0x1b, 0xb1, 0xfa];
const MAX_TOTAL: u64 = 400 * 1024 * 1024;

fn out_dir() -> String {
    let raw = std::fs::read("/proc/self/cmdline").unwrap_or_default();
    let pkg = String::from_utf8_lossy(&raw)
        .trim_matches(char::from(0))
        .trim()
        .to_string();
    if pkg.is_empty() {
        "/sdcard/Android/media/jp.co.cygames.umamusume/hachimi".to_string()
    } else {
        format!("/sdcard/Android/media/{}/hachimi", pkg)
    }
}

fn i32_at(b: &[u8], o: usize) -> i32 {
    i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// 返回 (总长度, version)
fn header_total(buf: &[u8]) -> Option<(usize, i32)> {
    if buf.len() < 0x120 || buf[0..4] != MAGIC {
        return None;
    }
    let ver = i32_at(buf, 4);
    if ver < 16 || ver > 40 {
        return None;
    }
    let mut end: u64 = 0x20;
    let mut i = 8usize;
    while i + 8 <= 0x120 {
        let o = i32_at(buf, i);
        let s = i32_at(buf, i + 4);
        if o >= 0 && s >= 0 {
            let e = o as u64 + s as u64;
            if e > end {
                end = e;
            }
        }
        i += 8;
    }
    if end < 0x1000 || end > MAX_TOTAL {
        return None;
    }
    Some((((end as usize) + 3) & !3usize, ver))
}

fn read_at(mem: &mut std::fs::File, addr: u64, len: usize) -> Option<Vec<u8>> {
    let mut out = vec![0u8; len];
    let mut got = 0usize;
    while got < len {
        if mem.seek(SeekFrom::Start(addr + got as u64)).is_err() {
            return None;
        }
        match mem.read(&mut out[got..]) {
            Ok(0) => return None,
            Ok(n) => got += n,
            Err(_) => return None,
        }
    }
    Some(out)
}

fn scan_once(round: u32) -> bool {
    let dir = out_dir();
    let _ = std::fs::create_dir_all(&dir);
    let maps = match std::fs::read_to_string("/proc/self/maps") {
        Ok(m) => m,
        Err(_) => return false,
    };
    if round == 0 {
        let _ = std::fs::write(format!("{}/proc_self_maps.txt", dir), &maps);
    }
    let mut mem = match std::fs::File::open("/proc/self/mem") {
        Ok(f) => f,
        Err(_) => return false,
    };

    let mut report = String::new();
    let mut scanned: u64 = 0;
    let mut regions: u32 = 0;

    for line in maps.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 2 {
            continue;
        }
        let perms = cols[1];
        if !perms.starts_with('r') || perms.contains('x') {
            continue;
        }
        let rng: Vec<&str> = cols[0].split('-').collect();
        if rng.len() != 2 {
            continue;
        }
        let (start, end) = match (
            u64::from_str_radix(rng[0], 16),
            u64::from_str_radix(rng[1], 16),
        ) {
            (Ok(a), Ok(b)) if b > a => (a, b),
            _ => continue,
        };
        let size = end - start;
        if size < 4096 || size > MAX_TOTAL {
            continue;
        }
        regions += 1;
        let name = cols.get(5).copied().unwrap_or("-");
        report.push_str(&format!(
            "{:x}-{:x} {:>9} {} {}\n",
            start,
            end,
            size,
            perms,
            name
        ));

        let mut off: u64 = 0;
        let chunk = 1024usize * 1024;
        while off < size {
            let want = std::cmp::min(chunk as u64, size - off) as usize;
            let buf = match read_at(&mut mem, start + off, want) {
                Some(b) => b,
                None => break,
            };
            scanned += buf.len() as u64;
            let mut i = 0usize;
            while i + 4 <= buf.len() {
                if buf[i] == MAGIC[0]
                    && buf[i + 1] == MAGIC[1]
                    && buf[i + 2] == MAGIC[2]
                    && buf[i + 3] == MAGIC[3]
                {
                    let avail = &buf[i..];
                    if let Some((total, ver)) = header_total(avail) {
                        let abs = start + off + i as u64;
                        if let Some(data) = read_at(&mut mem, abs, total) {
                            let path = format!("{}/global-metadata.dat", dir);
                            if std::fs::write(&path, &data).is_ok() {
                                let _ = std::fs::write(
                                    format!("{}/meta_scan_report.txt", dir),
                                    format!(
                                        "HIT round={} addr=0x{:x} version={} size={} scanned={}MB regions={}\n{}",
                                        round,
                                        abs,
                                        ver,
                                        total,
                                        scanned / 1048576,
                                        regions,
                                        report
                                    ),
                                );
                                let _ = std::fs::write(
                                    format!("{}/meta_hit.txt", dir),
                                    format!("0x{:x} {} {}\n", abs, ver, total),
                                );
                                return true;
                            }
                        }
                    }
                }
                i += 1;
            }
            off += buf.len() as u64;
        }
    }

    let _ = std::fs::write(
        format!("{}/meta_scan_report.txt", dir),
        format!(
            "round={} no_hit scanned={}MB regions={}\n{}",
            round,
            scanned / 1048576,
            regions,
            report
        ),
    );
    false
}

/// 启动就挂一个后台线程：先等 8s（Unity/il2cpp 初始化完），最多试 8 轮。
pub fn spawn_scan() {
    std::thread::spawn(|| {
        for round in 0..8u32 {
            let wait = if round == 0 { 8 } else { 20 };
            std::thread::sleep(std::time::Duration::from_secs(wait));
            if scan_once(round) {
                return;
            }
        }
    });
}
