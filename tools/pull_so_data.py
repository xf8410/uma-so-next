#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""从运行中的 SO 插件批量拉数据，产出可直接打包的目录。

**在电脑上跑，不要在手机上跑。** 前提是端口已经通到本机：
    adb forward tcp:18765 tcp:18765
脚本本身只是一个 HTTP 客户端，放到 /sdcard 里没有意义。

用法：
    python3 pull_so_data.py --all                 # 拉全部（不含 prefix 采样）
    python3 pull_so_data.py --p0 --prefix         # 只做 P0，含 tail20 采样
    python3 pull_so_data.py --p1 --summary 5      # 育成局内，5 次 /summary
    python3 pull_so_data.py --storage             # 只拉落盘归档
    python3 pull_so_data.py --all --redact        # 顺带脱敏 sid/viewer_id

默认地址 http://127.0.0.1:18765，输出到 ./uma-data-<日期>/。
只做 GET，不发任何写请求；不修改游戏状态。
"""

import argparse
import json
import re
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime
from pathlib import Path

DEFAULT_BASE = "http://127.0.0.1:18765"
SECRET_KEYS = {"sid", "viewer_id", "viewerid", "udid", "device_id", "deviceid"}

state = {"base": DEFAULT_BASE, "out": None, "manifest": None, "redact": False, "count": 0}


def log(msg):
    print(msg, flush=True)


def http_get(path, timeout=90, binary=False):
    url = state["base"].rstrip("/") + path
    req = urllib.request.Request(url, headers={"Accept": "*/*"})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = resp.read()
        return data if binary else data.decode("utf-8", "replace")


def record(name, path, note, size, ok):
    line = f"{name}\t{path}\t{datetime.now().isoformat(timespec='seconds')}\t{note}\t{'200' if ok else 'ERR'}\t{size}\n"
    with open(state["manifest"], "a", encoding="utf-8") as f:
        f.write(line)
    state["count"] += 1


def save(name, data, path, note=""):
    p = Path(state["out"]) / name
    p.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(data, str):
        p.write_text(data, encoding="utf-8")
        size = len(data.encode())
    else:
        p.write_bytes(data)
        size = len(data)
    record(name, path, note, size, True)
    log(f"  ok  {name:<34} {size:>10} B")
    return p


def fetch_json(name, path, note="", quiet=False):
    try:
        text = http_get(path)
    except Exception as exc:  # noqa: BLE001 - 逐条容错，不中断整批
        log(f"  ERR {name:<34} {path} -> {exc}")
        record(name, path, f"{note} {exc}", 0, False)
        return None
    try:
        data = json.loads(text)
    except json.JSONDecodeError:
        save(name, text, path, note + " (not json)")
        return None
    if state["redact"]:
        data = redact(data)
    save(name, json.dumps(data, ensure_ascii=False, indent=1), path, note)
    if not quiet:
        flag = data.get("ok", data.get("status", ""))
        if flag not in (True, "ok", 200):
            log(f"      note: {path} -> ok={flag} err={data.get('error', '')}")
    return data


def redact(node):
    if isinstance(node, dict):
        out = {}
        for k, v in node.items():
            if k.lower() in SECRET_KEYS and isinstance(v, str) and v:
                out[k] = "<redacted>"
            else:
                out[k] = redact(v)
        return out
    if isinstance(node, list):
        return [redact(v) for v in node]
    return node


def section_health():
    log("[health]")
    data = fetch_json("p0-health.json", "/health", "版本与端点清单")
    if data:
        eps = data.get("endpoints") or []
        log(f"  version={data.get('version')} endpoints={len(eps)}")
        for need in ("/storage/status", "/inherit/tree"):
            if need not in eps:
                log(f"  warn: 缺 {need}，可能不是 3.31.0 构建")
        if "/api/prefix" not in eps:
            log("  warn: 没有 /api/prefix，P0-1 需要换带 patch48 的构建")


def section_p0(with_prefix=False):
    log("[P0] 会话 / 设备 / mdb")
    fetch_json("p0-session.json", "/debug/session", "viewer/sid/app_ver/res_ver")
    fetch_json("p0-device.json", "/debug/device", "平台默认值")
    fetch_json("p0-mdb-schema.json", "/mdb/schema", "master.mdb 表结构")
    try:
        data = http_get("/mdb", timeout=180, binary=True)
        save("master.mdb", data, "/mdb", "master.mdb 整库")
    except Exception as exc:  # noqa: BLE001
        log(f"  ERR master.mdb -> {exc}")
        record("master.mdb", "/mdb", str(exc), 0, False)

    if with_prefix:
        log("[P0-1] tail20 采样")
        fetch_json("p0-prefix-diag.json", "/api/prefix/diag", "hook 状态", quiet=True)
        try:
            http_get("/api/prefix/reset")
            log("  已 reset。现在进游戏随便发一次请求，15 秒后自动取…")
            time.sleep(15)
            data = fetch_json("p0-tail20.json", "/api/prefix", "tail20 采样")
            if data and data.get("hex"):
                hx = data["hex"]
                tail = hx[72:112]
                log(f"  tail20 = {tail}")
                if tail.startswith("2e0826bc"):
                    log("  => 定案 A (2e0826bc)")
                elif tail.startswith("89588b86"):
                    log("  => 定案 B (89588b86)")
        except Exception as exc:  # noqa: BLE001
            log(f"  ERR /api/prefix -> {exc}（该构建可能没有 patch48）")


def section_p1(summary_times=3, interval=20):
    log("[P1] 育成局内")
    for i in range(1, summary_times + 1):
        fetch_json(f"p1-summary-{i:02d}.json", "/summary", f"第 {i} 次采样")
        if i < summary_times:
            log(f"  等待 {interval}s，期间推进一回合/做一次训练…")
            time.sleep(interval)
    fetch_json("p1-data.json", "/data", "训练数据")
    fetch_json("p1-training-result.json", "/training/result", "训练结果")
    fetch_json("p1-event-choices.json", "/api/event/choices", "事件选项")
    fetch_json("p1-events.json", "/events", "事件表")

    log("[P1] 继承线")
    for name in ("tree", "parent_records", "factor_tree", "win_saddle_table",
                 "full_compat", "relation_table", "race_history", "deck_runtime"):
        fetch_json(f"p1-inherit-{name}.json", f"/inherit/{name}", "继承")
    fetch_json("p1-succession-runtime.json", "/generate_succession/runtime_full", "继承运行态")


def section_storage(max_files=200, max_bytes=20 * 1024 * 1024):
    log("[P1] 落盘归档")
    status = fetch_json("p1-storage-status.json", "/storage/status", "存储状态")
    if not status:
        return
    sid = status.get("current_session_id")
    if not sid:
        log("  没有 current_session_id，跳过归档下载")
        return

    sessions, cursor, pages = [], "", 0
    while pages < 20:
        q = "/storage/sessions?limit=100" + (f"&after_session_id={cursor}" if cursor else "")
        page = fetch_json(f"p1-storage-sessions-{pages}.json", q, "会话列表", quiet=True)
        if not page:
            break
        sessions.extend(page.get("sessions", []))
        if not page.get("has_more"):
            break
        cursor = page.get("next_after_session_id") or page.get("next_session_id") or ""
        if not cursor:
            break
        pages += 1

    files, cursor, pages = [], 0, 0
    while pages < 50:
        q = f"/storage/files?session_id={sid}&limit=200" + (f"&after_file_id={cursor}" if cursor else "")
        page = fetch_json(f"p1-storage-files-{pages}.json", q, "文件索引", quiet=True)
        if not page:
            break
        files.extend(page.get("files", []))
        if not page.get("has_more"):
            break
        cursor = page.get("next_file_id") or 0
        pages += 1

    log(f"  session={sid} files={len(files)}")
    for item in files[:max_files]:
        fid = item.get("file_id")
        if fid is None:
            continue
        name = f"storage/{fid}_{re.sub(r'[^A-Za-z0-9_.-]', '_', str(item.get('relative_path', 'file')))[-80:]}"
        try:
            data = http_get(f"/storage/download?file_id={fid}", timeout=120, binary=True)
            if len(data) > max_bytes:
                log(f"  skip {name} ({len(data)} B > {max_bytes})")
                continue
            save(name, data, f"/storage/download?file_id={fid}", "归档文件")
        except Exception as exc:  # noqa: BLE001
            log(f"  ERR file {fid} -> {exc}")
            record(name, f"/storage/download?file_id={fid}", str(exc), 0, False)


def section_protocol():
    log("[P1] 协议归档")
    status = fetch_json("p1-storage-status.json", "/storage/status", "存储状态", quiet=True)
    sid = (status or {}).get("current_session_id")
    if not sid:
        log("  没有 session，跳过")
        return
    data = fetch_json("p1-exchanges.json", f"/api/sniff/exchanges?session_id={sid}&limit=200", "交换索引")
    if not data:
        return
    for item in (data.get("exchanges") or [])[:50]:
        rid = item.get("request_id")
        if rid is None:
            continue
        fetch_json(f"p1-exchange-{rid}.json",
                   f"/api/sniff/exchange?session_id={sid}&request_id={rid}",
                   "单次交换", quiet=True)


def section_p2():
    log("[P2] 方法表")
    for name, path in (
        ("p2-methods-all.json", "/il2cpp/dump_all_methods_dl"),
        ("p2-dumpclasses.json", "/debug/dumpclasses"),
        ("p2-methods-chara.json", "/methods/WorkSingleModeCharaData"),
        ("p2-fields-chara.json", "/fields/WorkSingleModeCharaData"),
    ):
        fetch_json(name, path, "方法/字段表")
        time.sleep(4)  # dumpclasses 是串行的，别催


def section_p3():
    log("[P3] 补充")
    for name, path in (
        ("p3-sniff-status.json", "/api/sniff/status"),
        ("p3-hooks-registry.json", "/hooks/registry"),
        ("p3-runtime-init.json", "/runtime/init_status"),
    ):
        fetch_json(name, path, "补充")


def main():
    ap = argparse.ArgumentParser(description="从运行中的 SO 插件批量拉数据")
    ap.add_argument("--base", default=DEFAULT_BASE, help="插件地址")
    ap.add_argument("--out", default=None, help="输出目录")
    ap.add_argument("--all", action="store_true", help="P0+P1+P2+P3（不含 prefix）")
    ap.add_argument("--p0", action="store_true")
    ap.add_argument("--p1", action="store_true")
    ap.add_argument("--p2", action="store_true")
    ap.add_argument("--p3", action="store_true")
    ap.add_argument("--storage", action="store_true", help="只拉落盘归档")
    ap.add_argument("--protocol", action="store_true", help="只拉协议归档")
    ap.add_argument("--prefix", action="store_true", help="P0-1 tail20 采样（需 /api/prefix）")
    ap.add_argument("--summary", type=int, default=3, help="/summary 采样次数")
    ap.add_argument("--interval", type=int, default=20, help="两次 /summary 间隔秒")
    ap.add_argument("--redact", action="store_true", help="脱敏 sid/viewer_id/udid/device_id")
    args = ap.parse_args()

    state["base"] = args.base
    state["redact"] = args.redact
    out = Path(args.out or f"uma-data-{datetime.now():%Y%m%d-%H%M%S}")
    out.mkdir(parents=True, exist_ok=True)
    state["out"] = out
    state["manifest"] = out / "manifest.txt"
    state["manifest"].write_text("file\tpath\ttime\tnote\thttp\tbytes\n", encoding="utf-8")

    log(f"target={state['base']}  out={out.resolve()}")

    any_section = any([args.all, args.p0, args.p1, args.p2, args.p3, args.storage, args.protocol])
    if not any_section:
        args.p0 = True

    if args.all or args.p0:
        section_health()
        section_p0(with_prefix=args.prefix)
    if args.all or args.p1:
        section_p1(summary_times=max(1, args.summary), interval=max(1, args.interval))
        section_storage()
        section_protocol()
    if args.all or args.p2:
        section_p2()
    if args.all or args.p3:
        section_p3()
    if args.storage:
        section_storage()
    if args.protocol:
        section_protocol()

    log(f"\n完成：{state['count']} 个文件 -> {out.resolve()}")
    log("打包前记得：grep -rEn '\\b[0-9a-f]{32}\\b' . 自查有没有漏 sid")


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(130)
