#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""ci_patch29 —— 本地 HTTP 服务改固定 worker + 有界队列（第 4 步）

现状：`for stream in listener.incoming() { std::thread::spawn(move || handle_http(stream)); }`
每个连接一个线程，没有上限。`/il2cpp/dump` 这类重端点在弱网/并发下会把线程数打爆
（栈 1MB/线程，几十个连接就是几十 MB 虚拟内存 + 调度抖动），且没有任何背压。

改法：
  * 4 个固定 worker 从有界队列取连接（容量 32）
  * 队列满时立刻回 503 并关闭，不排队、不 spawn
  * 保留原有的 read 5s / write 10s 超时
  * 计数：dropped(503 次数)、max_depth(队列高水位)，只进日志

行为差异：并发超过 36 时新连接拿 503（原来会全部接受但越来越慢）。
端点集合、响应体、路由逻辑都不动。
"""

import sys
from pathlib import Path

LIB = Path(__file__).resolve().parent / "src" / "lib.rs"

SPAWN_OLD = """                Ok(stream) => {
                    // \u2605 v3.18.8: spawn thread per request \u2014 prevents slow endpoint from blocking others
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(10)));
                    std::thread::spawn(move || handle_http(stream));
                }"""

SPAWN_NEW = """                Ok(stream) => {
                    // \u2605 ci_patch29: \u6709\u754c\u961f\u5217 + \u56fa\u5b9a worker\uff0c\u6ee1\u5373 503
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(10)));
                    http_enqueue(stream);
                }"""

WORKERS_ANCHOR = """        // \u2605 Start push-to-app loop (v3.10.0)
        std::thread::spawn(|| {
            push_loop();
        });
"""

WORKERS_NEW = """        // \u2605 Start push-to-app loop (v3.10.0)
        std::thread::spawn(|| {
            push_loop();
        });

        // \u2605 ci_patch29: \u56fa\u5b9a worker \u6c60
        http_spawn_workers();
"""

PREDEF = '''
// ===== ci_patch29: 本地 HTTP 有界队列 + 固定 worker =====
const HTTP_WORKERS: usize = 4;
const HTTP_QUEUE_CAP: usize = 32;

struct HttpJobQueue {
    q: std::sync::Mutex<std::collections::VecDeque<std::net::TcpStream>>,
    cv: std::sync::Condvar,
    closed: std::sync::atomic::AtomicBool,
}

static HTTP_JOBS: HttpJobQueue = HttpJobQueue {
    q: std::sync::Mutex::new(std::collections::VecDeque::new()),
    cv: std::sync::Condvar::new(),
    closed: std::sync::atomic::AtomicBool::new(false),
};
static HTTP_DROPPED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static HTTP_MAX_DEPTH: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn http_spawn_workers() {
    use std::sync::atomic::Ordering;
    for i in 0..HTTP_WORKERS {
        let _ = std::thread::Builder::new()
            .name(format!("ura-http-{}", i))
            .spawn(|| loop {
                let job = {
                    let mut q = match HTTP_JOBS.q.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    while q.is_empty() {
                        if HTTP_JOBS.closed.load(Ordering::Acquire) {
                            return;
                        }
                        q = match HTTP_JOBS.cv.wait(q) {
                            Ok(g) => g,
                            Err(p) => p.into_inner(),
                        };
                    }
                    q.pop_front()
                };
                if let Some(stream) = job {
                    handle_http(stream);
                }
            });
    }
}

fn http_enqueue(stream: std::net::TcpStream) {
    use std::sync::atomic::Ordering;
    use std::io::Write;
    {
        let mut q = match HTTP_JOBS.q.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if q.len() >= HTTP_QUEUE_CAP {
            drop(q);
            HTTP_DROPPED.fetch_add(1, Ordering::Relaxed);
            // 尽力回一个 503：写不出去就直接关，不阻塞接入循环
            let _ = (&stream).write_all(
                b"HTTP/1.1 503 Service Unavailable\\r\\nContent-Length: 0\\r\\nConnection: close\\r\\n\\r\\n",
            );
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return;
        }
        q.push_back(stream);
        let depth = q.len();
        let prev = HTTP_MAX_DEPTH.load(Ordering::Relaxed);
        if depth > prev {
            HTTP_MAX_DEPTH.store(depth, Ordering::Relaxed);
        }
    }
    HTTP_JOBS.cv.notify_one();
}
'''

def fail(msg):
    print("::error::ci_patch29: " + msg)
    return 1


def main():
    if not LIB.exists():
        return fail("找不到 src/lib.rs")
    s = LIB.read_text(encoding="utf-8")
    before = len(s)

    if "ci_patch29" in s:
        print("ci_patch29: 已应用，跳过")
        return 0

    # 1) 插入 worker 池定义（放在 start_http_server 之前）
    anchor = "fn start_http_server() {"
    if s.count(anchor) != 1:
        return fail("start_http_server 锚点命中 %d 次" % s.count(anchor))
    s = s.replace(anchor, PREDEF.lstrip("\n") + "\n" + anchor, 1)

    # 2) 启动 worker
    if s.count(WORKERS_ANCHOR) != 1:
        return fail("push_loop 锚点命中 %d 次" % s.count(WORKERS_ANCHOR))
    s = s.replace(WORKERS_ANCHOR, WORKERS_NEW, 1)

    # 3) 连接分发改入队
    if s.count(SPAWN_OLD) != 1:
        return fail("per-request spawn 锚点命中 %d 次" % s.count(SPAWN_OLD))
    s = s.replace(SPAWN_OLD, SPAWN_NEW, 1)

    for bad in ("std::thread::spawn(move || handle_http(stream))",):
        if bad in s:
            return fail("残留 per-request spawn")

    for need in ("http_enqueue(stream)", "http_spawn_workers()", "HTTP_QUEUE_CAP", "HTTP_DROPPED"):
        if need not in s:
            return fail("缺少: " + need)

    LIB.write_text(s, encoding="utf-8")
    print("ci_patch29: OK  lib.rs %d -> %d 字符（4 worker + 队列 32 + 503 背压）" % (before, len(s)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
