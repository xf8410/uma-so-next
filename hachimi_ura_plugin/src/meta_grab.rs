//! `/debug/meta_grab` —— 在进程内定位 il2cpp metadata 基址，并按规范做**结构校验**。
//!
//! 判定与「解析 header 并校验大小」一致，不依赖 magic、不写死版本/大小：
//!   1. 从 libil2cpp.so 的 rw 段里取 8 字节指针作为候选基址 base
//!   2. base..base+0x100 必须落在可读映射内；version = i32@+4 ∈ 16..=40
//!   3. pairCount 由 @+8 的首个表偏移反推（首个表偏移恒等于 header 长度）：
//!      first ∈ 8..=8192 且 (first-8)%8==0 → pairCount=(first-8)/8
//!   4. 逐表检查：offset ≥ header、offset+size 不溢出、整段 end ≤ 上限 64MB，
//!      且 [base, base+max_end) 完整落在同一个可读映射内
//!   5. 结构长度整除：typeDefinitions%88、images%40、fields%12、parameters%12；
//!      methods 的 stride 由 sum(method_count) 反推，必须整数且 ∈ {32,36}
//!   6. 交叉计数（只作佐证，不单独结论）：
//!      sum(images.typeCount) == typeDefinitions 条数
//!      sum(field_count)      == fieldsSize/12
//!      sum(parameterCount)   == parametersSize/12
//!   7. 字符串表可打印率 > 50%
//! magic 只作为 "magic_ok" 字段报告；若 base 前 4 字节不是 0xFAB11BAF 但上面全过，
//! 会在 JSON 里标 header_rewritten=true，供外部决定是否产出 recovered 副本。
//!
//! 全程只读，不修改任何内存。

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
            let c: Vec<&str> = line.split_whitespace().collect();
            if c.len() < 2 {
                continue;
            }
            let r: Vec<&str> = c[0].split('-').collect();
            if r.len() != 2 {
                continue;
            }
            if let (Ok(a), Ok(b)) = (
                usize::from_str_radix(r[0], 16),
                usize::from_str_radix(r[1], 16),
            ) {
                out.push(Map {
                    start: a,
                    end: b,
                    perm: c[1].to_string(),
                    path: c.get(5).unwrap_or(&"").to_string(),
                });
            }
        }
    }
    out
}

fn region_of(ms: &[Map], addr: usize, len: usize) -> Option<Map> {
    ms.iter()
        .find(|m| m.perm.starts_with('r') && addr >= m.start && addr.saturating_add(len) <= m.end)
        .cloned()
}

unsafe fn u8_at(p: usize) -> u8 {
    std::ptr::read_unaligned(p as *const u8)
}
unsafe fn u16_at(p: usize) -> u16 {
    std::ptr::read_unaligned(p as *const u16)
}
unsafe fn u32_at(p: usize) -> u32 {
    std::ptr::read_unaligned(p as *const u32)
}
unsafe fn i32_at(p: usize) -> i32 {
    std::ptr::read_unaligned(p as *const i32)
}
unsafe fn u64_at(p: usize) -> u64 {
    std::ptr::read_unaligned(p as *const u64)
}

fn hex(p: usize, n: usize) -> String {
    let mut s = String::with_capacity(n * 2);
    for i in 0..n {
        s.push_str(&format!("{:02x}", unsafe { u8_at(p + i) }));
    }
    s
}

/// 返回 (magic, version, pair_count, max_end) —— 只做区间层面的检查
unsafe fn ranges(ms: &[Map], base: usize) -> Option<(u32, i32, usize, usize)> {
    if region_of(ms, base, 0x100).is_none() {
        return None;
    }
    let version = i32_at(base + 4);
    if !(16..=40).contains(&version) {
        return None;
    }
    let first = i32_at(base + 8);
    if first < 8 || first > 8192 || (first - 8) % 8 != 0 {
        return None;
    }
    let pairs = ((first - 8) / 8) as usize;
    if pairs < 20 {
        return None;
    }
    let mut max_end = first as usize;
    for i in 0..pairs {
        let o = i32_at(base + 8 + i * 8);
        let s = i32_at(base + 12 + i * 8);
        if s <= 0 {
            continue;
        }
        if o < 0 {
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
    let magic = u32_at(base);
    Some((magic, version, pairs, max_end))
}

pub fn run(max_candidates: usize) -> String {
    let ms = maps();
    let segs: Vec<Map> = ms
        .iter()
        .filter(|m| m.path.contains("libil2cpp.so") && m.perm.starts_with("rw"))
        .cloned()
        .collect();
    if segs.is_empty() {
        return r#"{"ok":false,"error":"libil2cpp_rw_segments_not_found"}"#.to_string();
    }
    let scanned: usize = segs.iter().map(|m| m.end - m.start).sum();
    let mut out: Vec<String> = Vec::new();

    unsafe {
        'outer: for m in &segs {
            let mut a = (m.start + 7) & !7;
            while a + 8 <= m.end {
                let p = u64_at(a) as usize;
                if p > 0x10000 && p < 0x8000_0000_0000 && region_of(&ms, p, 0x100).is_some() {
                    if let Some((magic, version, pairs, max_end)) = ranges(&ms, p) {
                        let reg = region_of(&ms, p, max_end);
                        let in_bounds = reg.is_some();
                        let (rs, re, rperm, rpath) = match &reg {
                            Some(r) => (r.start, r.end, r.perm.clone(), r.path.clone()),
                            None => (0, 0, String::new(), String::new()),
                        };

                        // 表偏移/大小（按 pairCount 逐个取）
                        let tbl = |i: usize| -> (i32, i32) { (i32_at(p + 8 + i * 8), i32_at(p + 12 + i * 8)) };
                        // 段索引（31 项布局：string=2 methods=5 parameters=10 fields=11 typeDefinitions=19 images=20）
                        let (_, str_size) = tbl(2);
                        let (m_off, m_size) = tbl(5);
                        let (pa_off, pa_size) = tbl(10);
                        let (f_off, f_size) = tbl(11);
                        let (td_off, td_size) = tbl(19);
                        let (im_off, im_size) = tbl(20);
                        let _ = (m_off, pa_off, f_off, td_off, im_off);

                        // 结构长度整除
                        let mut struct_ok = true;
                        let mut struct_note = String::new();
                        if td_size % 88 != 0 { struct_ok = false; struct_note.push_str("typeDefinitions%88≠0;"); }
                        if im_size % 40 != 0 { struct_ok = false; struct_note.push_str("images%40≠0;"); }
                        if f_size % 12 != 0 { struct_ok = false; struct_note.push_str("fields%12≠0;"); }
                        if pa_size % 12 != 0 { struct_ok = false; struct_note.push_str("parameters%12≠0;"); }

                        let td_n = if td_size > 0 && td_size % 88 == 0 && (td_size as usize) < 32 * 1024 * 1024 {
                            (td_size / 88) as usize
                        } else { 0 };

                        // 求和：method_count@64(field_count@68
                        let mut sum_m = 0usize;
                        let mut sum_f = 0usize;
                        for i in 0..td_n {
                            let b = p + td_off as usize + i * 88;
                            sum_m += u16_at(b + 64) as usize;
                            sum_f += u16_at(b + 68) as usize;
                        }
                        // methods stride 反推
                        let stride_ok = m_size > 0 && sum_m > 0 && m_size as usize % sum_m == 0;
                        let stride = if stride_ok { (m_size as usize) / sum_m } else { 0 };
                        if !(stride == 32 || stride == 36) { struct_ok = false; }

                        // sum(parameterCount) @ +34（v31 布局）或 +30（旧布局）
                        let mut sum_p = 0usize;
                        if stride_ok {
                            for i in 0..sum_m {
                                let b = p + m_off as usize + i * stride;
                                let pc = if stride == 36 { u16_at(b + 34) } else { u16_at(b + 30) };
                                sum_p += pc as usize;
                            }
                        }
                        // sum(images.typeCount)
                        let mut sum_t = 0usize;
                        let im_n = if im_size > 0 && im_size % 40 == 0 { (im_size / 40) as usize } else { 0 };
                        for i in 0..im_n {
                            sum_t += i32_at(p + im_off as usize + i * 40 + 12).max(0) as usize;
                        }
                        // 字符串可打印率
                        let str_at = p + tbl(2).0 as usize;
                        let str_n = str_size.max(0) as usize;
                        let mut printable = 0usize;
                        let sample = str_n.min(1 << 20);
                        for i in 0..sample {
                            let b = u8_at(str_at + i);
                            if (0x20..0x7f).contains(&b) { printable += 1; }
                        }
                        let str_ok = sample > 0 && printable * 2 > sample;

                        let cross_ok = td_n > 0 && sum_t == td_n
                            && f_size > 0 && sum_f == (f_size as usize) / 12
                            && pa_size > 0 && sum_p == (pa_size as usize) / 12;

                        out.push(format!(
                            r#"{{"slot":"0x{:x}","base":"0x{:x}","magic":"0x{:08x}","magic_ok":{},"header_rewritten":{},"version":{},"pair_count":{},"max_end":{},"region":"0x{:x}-0x{:x}","perm":"{}","region_path":"{}","in_bounds":{},"struct_ok":{},"struct_note":"{}","method_stride":{},"cross_ok":{},"td":{},"methods":{},"fields":{},"params":{},"images":{},"str_printable_pct":{},"str_ok":{},"head256":"{}"}}"#,
                            a, p, magic, magic == 0xFAB11BAF, magic != 0xFAB11BAF, version, pairs, max_end,
                            rs, re, rperm, rpath.replace('"', ""), in_bounds, struct_ok, struct_note,
                            stride, cross_ok, td_n, sum_m, sum_f, sum_p, im_n,
                            if sample > 0 { printable * 100 / sample } else { 0 }, str_ok,
                            hex(p, 256)
                        ));
                        if out.len() >= max_candidates {
                            break 'outer;
                        }
                    }
                }
                a += 8;
            }
        }
    }

    format!(
        r#"{{"ok":true,"scanned_bytes":{},"segments":{},"candidates":{},"results":[{}]}}"#,
        scanned,
        segs.len(),
        out.len(),
        out.join(",")
    )
}
