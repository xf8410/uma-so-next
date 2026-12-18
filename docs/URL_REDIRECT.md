# URL 重定向层（url_redirect）—— 路线 A 第一步

官方客户端自己画 UI / 3D / 剧情；插件只把 `WWWRequest.Post` 的请求 URL 改到本地或自建服务。
本模块是纯配置层：**默认关闭，未命中不改，任何异常都放行原 URL**。

## 落点

`Cute.Http.WWWRequest.Post(string url, byte[] postData, Dictionary headers)`
（`lib.rs` 的 `post_hook_handler` 本来就 hook 了这个函数，之前只记录、不改写）。

```
Post(原 URL)
  ├─ 记录原 URL → PENDING_URL（resp_inject 按它匹配端点）
  ├─ url_redirect::maybe_rewrite(url) 命中？→ 新建 Il2CppString（zh_string_keepalive 保活）
  └─ original(this, 新URL 或 原URL, post_data, headers)
```

- 只改请求 URL，`post_data` / `headers` 原样传下去。
- 响应侧仍然走官方 `DecompressResponse` 钩子：命中 `resp_inject` 规则就顶掉 body。
- 走 URL 重定向到本地 HTTP 时，需要注意官方 `insecureHttpOption=0`（明文被禁）；
  本地服务请用 HTTPS，或者用 `hosts: ["*"]` 之外的白名单只挑 API 域名（默认只匹配 `api.games.umamusume.jp`）。

## 配置

文件：`/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/url_redirect.json`

```json
{
  "enabled": true,
  "target": "https://127.0.0.1:8443",
  "hosts": ["api.games.umamusume.jp"],
  "prefix": "/umamusume/"
}
```

- `hosts` 为空 = 只匹配 `api.games.umamusume.jp`；`"*"` 匹配任意 host。
- `prefix` 为空 = 不限路径，否则只改以该前缀开头的路径。
- 改写结果：`target`（去掉末尾 `/`）拼接原 URL 的 `path + query`（含 `/umamusume/...` 原样保留）。
- 文件 mtime 变化自动热载（2 秒节流）；JSON 解析失败时保留上一份配置并记录 `last_error`。

## HTTP 端点（127.0.0.1:18765）

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/redirect/status` | 当前配置、命中/改写计数、最近一次改写的 URL |
| GET | `/api/redirect/reload` | 重读配置文件 |
| GET | `/api/redirect/toggle?on=1` | 开/关（会写回配置文件；未配置 target 时拒绝开启） |
| POST | `/api/redirect/config` | body 为整份 JSON 配置，落盘并热载 |

```bash
curl -s http://127.0.0.1:18765/api/redirect/status
curl -s -X POST http://127.0.0.1:18765/api/redirect/config \
  -d '{"enabled":true,"target":"https://127.0.0.1:8443","hosts":["api.games.umamusume.jp"],"prefix":"/umamusume/"}'
curl -s "http://127.0.0.1:18765/api/redirect/toggle?on=0"
```

## 同时接上的 resp_inject（响应注入）

`src/resp_inject.rs` 是路线 A 的响应侧：在 `DecompressResponse` 出口按 URL 等值匹配
`/sdcard/Android/data/jp.co.cygames.umamusume/files/uma_so/inject/<endpoint>.json` 并顶掉 body。
端点（同样登记进 `BOOT_SAFE_EXACT`，开机阶段即可用）：

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/inject/status` | 规则数 / 命中去重 / pending 缺口列表 |
| GET | `/api/inject/reload` | 重扫规则目录 |
| GET | `/api/inject/toggle?on=1` | 开关（默认关闭） |
| POST | `/api/inject/rule?path=/tool/start` | body 即响应 JSON，落盘并热载 |
| GET | `/api/inject/seed` | 把本次抓包环里的 JSON 响应按端点落成规则文件 |
| GET | `/api/inject/pending/clear` | 清空缺口列表 |

## 构建

分支 `feat/url-redirect` 推送即触发 `.github/workflows/build-inject-redirect.yml`（与 `build-so` 同一条补丁链）：
链 `1..25 + 41` 之后追加 `ci_patch49_inject_redirect.py`，`--features matsuri` 编 arm64，
产物发布到 Release `builds-urlredirect`：
`libhachimi_ura-3.32.0-urlredirect-<sha8>.so`。