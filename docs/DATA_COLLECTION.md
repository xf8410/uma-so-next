# SO 数据采集清单（3.31.0）

> 目标：用你手上的 SO 连接工具，把「自研客户端 / 登录器」还缺的数据一次扒完。
> 全部走本机 HTTP，不改游戏、不改包。端口默认 `18765`。
>
> 配套脚本：`tools/pull_so_data.py`（本仓 `uma-so-next`）。懒人版：`python3 pull_so_data.py --all`。
> **脚本跑在电脑上**，不是手机上：先 `adb forward tcp:18765 tcp:18765`，再执行。

---

## 0. 开抓前先确认（2 分钟）

```bash
curl -s http://127.0.0.1:18765/health
```

看三件事：

| 检查项 | 期望 | 不对怎么办 |
|---|---|---|
| `version` | `3.31.0` | 不是就先换 SO，后面的字段对不上 |
| `endpoints` 里有 `/storage/status`、`/inherit/tree` | 有 | 没有说明装的是 3.30 以前的构建 |
| `endpoints` 里有 `/api/prefix` | **有最好，没有也能做** | 见 P0-1 的替代方案 |

顺手记下来，写进 `manifest.txt`：手机型号、Android 版本、游戏版本、Hachimi Edge 版本。

---

## P0 · 三条硬缺口（先做这个，30 分钟内）

### P0-1 tail20 定案 ← 最高优先

**为什么**：`2.33.2` 的 tail20 有两个候选（`2e0826bc…` / `89588b86…`）。选错的表现是 GCM tag 失败 / 205，和"公钥用错"一模一样，事后极难区分。

**有 `/api/prefix` 的构建**（uma-so 带 patch48 的产物）：

```bash
curl -s http://127.0.0.1:18765/api/prefix/reset
# 现在进游戏，随便发一次请求（进育成 / 领邮件 / 打开编成）
curl -s http://127.0.0.1:18765/api/prefix > p0-tail20.json
```

判定：取 `hex` 的第 72–112 个字符（即 `[0x24:0x38]`，20 字节）。
- `2e0826bc4cd8ca10575758e92d2cbc41b8ba3b39` → 定案 A
- `89588b860c230fa3bef65b770a5b46c71e09f172` → 定案 B

**没有 `/api/prefix`**：`/api/sniff/metadata` 也替代不了。已用你仓里的样本验过：

```
captures/sniff-uma.jsonl 里 13 条请求体，首字节全是 msgpack 标记
  8f / de 00 11 / de 00 10 …
没有一条是 a6 00 00 00
```

原因：插件 hook 的是 `HttpHelper.CompressRequest` 的**入参**，那是裸 msgpack；
170B 信封是之后在 native 层（`LZ4_compress_default_ext` 之前）拼的，托管层看不到。
所以只有两条路：
1. 换装 uma-so 的 `builds` 产物（带 patch48）；
2. 在 **TLS/wire 层**抓一次原始请求体（Base64 解码后 `[0x24:0x38]` 就是 tail20），
   但必须用当前公钥 `7db3ffcf…` 的新鲜抓包，仓里 `live_prefix.json` 是旧公钥样本，不能用。

**交付**：`p0-tail20.json`（整份原样，不要自己裁）。

### P0-2 会话快照

```bash
curl -s http://127.0.0.1:18765/debug/session > p0-session.json
curl -s http://127.0.0.1:18765/debug/device  > p0-device.json
```

要的是 `viewer_id / sid / app_ver / res_ver` 四个字段能不能实时取到。`tail20` 这里是 `null` 属正常，它靠 P0-1 补。

### P0-3 master.mdb 整库

```bash
curl -s -o master.mdb http://127.0.0.1:18765/mdb
curl -s http://127.0.0.1:18765/mdb/schema > p0-mdb-schema.json
```

`/mdb` 直接返回二进制整库（`Content-Disposition: master.mdb`），不用分页。
这是 644 张表的唯一真源，自托管客户端解 VFS 也靠它对齐。

---

## P1 · 育成局内数据（一局，20–30 分钟）

进一局育成，从 T1 开始。**每回合抓一次 `/summary`**，文件名带回合号：

```bash
curl -s http://127.0.0.1:18765/summary > p1-summary-T01.json
```

至少覆盖这几个时点，缺一个都不行：

| 时点 | 文件 | 为什么 |
|---|---|---|
| T1 刚进 | `p1-summary-T01.json` | 初始值基线 |
| 第一次训练后 | `p1-summary-T01-after.json` | 属性增量、体力扣减 |
| 第一次事件 | `p1-summary-event1.json` | 事件选项与 buff |
| 中盘（T30 左右） | `p1-summary-T30.json` | 支援卡人头、羁绊 |
| 结算前 | `p1-summary-last.json` | 终值、技能池 |

配套：

```bash
curl -s http://127.0.0.1:18765/data            > p1-data.json
curl -s http://127.0.0.1:18765/training/result > p1-training-result.json
curl -s http://127.0.0.1:18765/api/event/choices > p1-event-choices.json
curl -s http://127.0.0.1:18765/events          > p1-events.json
```

### 继承线（K 批次，一次抓全）

```bash
for p in tree parent_records factor_tree win_saddle_table full_compat \
         relation_table race_history deck_runtime; do
  curl -s "http://127.0.0.1:18765/inherit/$p" > "p1-inherit-$p.json"
done
curl -s http://127.0.0.1:18765/generate_succession/runtime_full > p1-succession-runtime.json
```

### 落盘归档（K 批次）

```bash
curl -s http://127.0.0.1:18765/storage/status   > p1-storage-status.json
curl -s http://127.0.0.1:18765/storage/sessions > p1-storage-sessions.json
# 用 status 里的 current_session_id 替换下面
curl -s "http://127.0.0.1:18765/storage/files?session_id=<SID>" > p1-storage-files.json
# 对 files 里每个 file_id：
curl -s -o "storage/file_<id>.bin" "http://127.0.0.1:18765/storage/download?file_id=<id>"
```

### 协议归档（认证 4 端点的 body 在这里）

```bash
curl -s "http://127.0.0.1:18765/api/sniff/exchanges?session_id=<SID>&limit=200" > p1-exchanges.json
curl -s "http://127.0.0.1:18765/api/sniff/exchange?session_id=<SID>&request_id=<N>" > p1-exchange-<N>.json
```

重点找 `tool/start_session`、`load/index`、`tool/start_session` 的 request/response 文件。

---

## P2 · 方法表（游戏每次更新都要重抓）

```bash
curl -s -o p2-methods-all.json http://127.0.0.1:18765/il2cpp/dump_all_methods_dl
curl -s -o p2-dumpclasses.json  http://127.0.0.1:18765/debug/dumpclasses
curl -s http://127.0.0.1:18765/methods/WorkSingleModeCharaData > p2-methods-chara.json
curl -s http://127.0.0.1:18765/fields/WorkSingleModeCharaData  > p2-fields-chara.json
```

- `dumpclasses` 是串行的，**间隔 ≥4 秒**，一次一个类，别并发（会 ANR）。
- 大响应超过 2 MB 的走 `_dl` 版本，别用普通版。

---

## P3 · 可选补充

```bash
curl -s http://127.0.0.1:18765/api/sniff/status  > p3-sniff-status.json
curl -s http://127.0.0.1:18765/api/sniff/metadata > p3-sniff-metadata.json
curl -s http://127.0.0.1:18765/hooks/registry   > p3-hooks-registry.json
curl -s http://127.0.0.1:18765/runtime/init_status > p3-runtime-init.json
```

`/api/sniff/metadata` 的 `body_hex` 是明文 msgpack，适合补字段语义；但**信封字节不在里面**，别指望它定 tail20。

---

## 交付方式

一个 zip，目录结构照上面：

```
uma-data-20261206.zip
├── manifest.txt          # 每条：URL、时间、游戏状态、HTTP 状态、字节数
├── p0/
├── p1/
├── p2/
├── p3/
├── storage/
└── master.mdb
```

`manifest.txt` 每行一条，格式随意，例如：

```
p1-summary-T01.json  /summary  2026-12-06T20:10:03  T1刚进  200  18342
```

### 脱敏（发之前必做）

`p0-session.json`、`storage/`、`p1-exchanges.json` 里会有真实 `sid`（32 hex）、`viewer_id`（9 位）、`udid`、内网 IP。

```bash
# 快速自查，有没有漏
grep -rEn '\b[0-9a-f]{32}\b' . | head
```

脚本加 `--redact` 会自动把 `sid / viewer_id / udid / device_id` 的值替换成 `<redacted>`，但归档文件里的字节它动不了，那部分手工确认。

---

## 三条别做的事

1. **别重复做 mitm**。`sniff-uma.jsonl` 1529 条里只有 25 条带 body，网络层已经榨干了。
2. **别批量拉 60 多个 `/debug/*`**。边际收益接近 0，还容易把主线程泵拖到 503。
3. **别把原始 sid 发出来**。会话能直接接管账号，比密码还敏感。

---

## 如果只有 30 分钟

只做这三条，其他都可以后补：

1. `P0-1` tail20（定案后 `uma-client` 的测试向量才能锁死）
2. `P0-3` master.mdb（一次下载，后面所有数值都对它）
3. `P1` 里 T1 / T30 / 结算前三份 `/summary`

这三样到手，我就能把「协议层 + 数据层」的骨架搭起来，剩下的都是填空。
