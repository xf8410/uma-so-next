# 赛马娘日服 CDN 抓取 —— 现场记录

> 目的：从 `prd-storage-app-umamusume.akamaized.net` 把日服资源全量镜像下来，**不靠手机重新下载**。
> 状态：节点通了、根清单解了、抓取器就位，**只差一条 32 字符清单名**。

## 1. 节点（2026-12-05 实测）

国内直连必 `403 Access Denied`（Akamai 按客户端 IP 判区），必须走日区出口：

| 节点 | 类型 | 判定 | CDN 延迟 |
|---|---|---|---|
| `8.209.255.13:3128` | HTTP CONNECT | 出口 = Japan | 0.9s |
| `45.77.27.98:10801` | SOCKS5 | Japan | 8s |
| `160.251.176.185:1080` | SOCKS5 | Japan | 10s |

## 2. 根清单（已拿到并解开）

```
URL   .../dl/resources/Manifest/ZQ/ZQFWDCIVBSFX3CQRW6QLC2SY7BCYN6N5
帧    77B  LZ4 frame，单块「不压缩」存放：04 22 4d 18 | 40 40 c0 | 3e000080 | 62B | 00000000
明文  62B = 12B 头 + 3 × { name\0 + tag(860a) + 8B value }
      Windows / iOS / Android
```

明文只给 8 字节定长值，**没有 32 字符名**。已排除的推导：hex、base32、base32 补零、base36 补零到 32 位、sha1(名+值) —— 全 404。

## 3. 从运行中的游戏里读到的（uma-so 插件 `127.0.0.1:18765`）

```
GameDefine.GetManifestUrl()                     → .../dl/resources/Manifest/
GameDefine.GetDirectRootManifestUrl("")         → .../dl//manifests/manifestdat/
GameDefine.get_ResourceServerURLForManifest()   → https://prd-storage-game-umamusume.akamaized.net/dl/
AssetBundleHelper.UsingManifest()               → true
AssetBundleHelper.IsNeedManifestSetup()         → true
```

`manifests/manifestdat/` 是**API 侧端点**（游戏向服务端要清单名），不是 CDN 目录 —— 所以清单名只能从一次真实请求里截。

## 4. 抓取器

```bash
node cdn/tools/fetch.js get Manifest/ZQ/ZQFWDCIVBSFX3CQRW6QLC2SY7BCYN6N5
node cdn/tools/fetch.js bulk index.csv     # 每行 path[,size]，8 并发 + 断点续传
```

## 5. 卡点与下一步

缺：`Manifest/{平台}/xx/{32字符}` 里那 32 字符。

拿法（任一）：
1. 游戏挂日区节点冷启动 → API 发 `manifests/manifestdat/` → 插件 `/api/sniff/metadata` 截到清单名；
2. 直接给 `ManifestDB`（sqlite，表 `a`：`n`=路径 `h`=hash）→ 生成 index.csv，跳过解析。

拿到后：`fetch.js bulk` 全量拉 → 本仓 `cdn/index.csv` + `cdn/manifest.json` 落盘存档。

## 6. 别做的事

- 别让手机重下 77G：数据在手机私有目录，且 CDN 拉取不需要本地数据；
- 别直连 CDN：403；
- 别用同一个 hash 换目录：`Manifest` / `Generic` / `Windows` 是独立命名空间。