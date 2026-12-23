# qoqxkaqoq-today

Agent2API 第三方提供商插件：**Today AI 国内站**（todayai.cn）。

- 插件 ID：`qoqxkaqoq-today`
- Provider ID：`today`
- 协议：`protocol: 1` / `abi: 1`
- 许可证：AGPL-3.0-only
- 作者 / 维护者：`qoqxkaqoq`（https://github.com/qoqxkaqoq）

## 安装

1. Agent2API → 插件 → 更多操作 → **从 GitHub 仓库安装**，输入 `qoqxkaqoq/qoqxkaqoq-today`；
2. 或从 [Releases](https://github.com/qoqxkaqoq/qoqxkaqoq-today/releases) 下载 `qoqxkaqoq-today-<version>-wasm32-unknown-unknown.zip`，用「从文件安装」；
3. 也可以直接依赖 GitHub 标签自动收录（仓库已带 `agent2api-plugin` Topic）。

安装后到账号页添加「Today AI 国内站」账号，再在模型管理页刷新上游模型目录。

## 仓库结构

| 路径 | 说明 |
| --- | --- |
| `pack.json` | 根目录插件清单（自动收录要求位于仓库根目录） |
| `wasm.json` | 根目录 WASM 能力与联网来源清单 |
| `src/lib.rs` | 插件入口，固定选择站点区域 |
| `crates/today-core` | 双站共享协议实现 |
| `assets/`、`licenses/` | 图标与许可文本 |
| `scripts/pack.mjs`、`scripts/verify.mjs` | 打包与校验脚本（零依赖） |

## 从源码构建

需要 Rust stable + `wasm32-unknown-unknown` 目标、Node.js 20+。

```bash
node scripts/pack.mjs root      # 构建并生成 dist/<id>-<version>-wasm32-unknown-unknown.zip 与 .sha256
node scripts/verify.mjs dist/<id>-<version>-wasm32-unknown-unknown.zip
```

## 权限说明

联网来源与所需宿主能力见 `wasm.json`。插件不读取本地目录，不携带 UI。

## 接口渠道归属

采用**官方 Windows PC 桌面渠道**（解包官方国内桌面版安装包 `v1.31.1` 核对实现，并用真实 Pro 账号实测）：

- **请求头来源验证**：解包官方安装包源码 + 隔离启动官方桌面版用 CDP 抓取 `requestWillBeSentExtraInfo`（网络栈最终发出的真实请求头）双重核对一致。
- **统一 PC 桌面请求头**：`X-Client-Platform: windows-client`、`X-App-Version: 1.31.1`、`User-Agent: Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/150.0.7871.250 Safari/537.36 TodayDesktop/1.31.1 TodayPlatform/Windows`、完整能力头（含 `pricing.model_options.v2`），`Origin: http://today-desktop.localhost`、`Referer: http://today-desktop.localhost/`，`X-Client-Capabilities` 统一使用桌面端唯一能力串。Cookie 换 token（`/api/token`）亦使用同一 UA、平台头与回环 Origin，验证码登录请求使用同一 UA。
- **使用的接口（桌面端与网页版共用）**：手机 OTP 登录 `/api/auth/*`、Cookie 换 token `/api/token`、`GET /v1/users/me`、`GET /v1/pricing/status`、`PUT /v1/pricing/model-option`（切档兜底，实测 200）、`GET /v1/model-services/catalog`、`GET /v1/model-services/selection`、`PUT /v1/model-services/selection`（切档，请求体 `{optionId, providerId?}`，桌面渠道实测 200）、`POST /v1/messages`（`new_task` 独立任务会话）、`GET /v1/conversations/messages`。
- **不再混用 Android 渠道**：原「目录/切档走 Android 头 + `type:"official"`、对话走 Web」会导致同一账号在请求间切换客户端平台标识；现全部统一为桌面渠道。`/registry/devices` 仅用于桌面端 WebSocket 长连接设备标识，本插件 HTTP 轮询不调用。

## 更新记录

### 0.1.3
- **消除渠道混用，全部接口统一为官方 Windows PC 桌面渠道**（解包官方桌面端安装包核对源码并实测）：
  - 统一请求身份为官方桌面版：`X-Client-Platform: windows-client`、`X-App-Version: 1.31.1`、完整桌面 `User-Agent`（含 `TodayDesktop/1.31.1 TodayPlatform/Windows`），`Origin`/`Referer` 对齐桌面端本地回环域 `http://today-desktop.localhost`；`/api/token` 换票请求同步使用一致的 UA、平台头与回环 Origin。全请求统一使用桌面端唯一能力串。
  - 模型目录、查档、切档不再切 Android 身份，改走桌面端与网页版共用的 `/v1/model-services/*`（切档 body `{optionId, providerId?}`），保留同为桌面/网页共用的 `PUT /v1/pricing/model-option` 作为切档兜底（400/404/405/422/501 时回退，国内实测 200）。
  - 移除 HTTP 模式下多余的 `/registry/devices` 调用，`X-Device-Id` 使用本地稳定 `web_<uuid>`。

### 0.1.2
- **国内站对话改用 canonical 独立任务会话（`new_task`），彻底修复串上下文、串答案与提前截断**（基于国内站真实账号实测）：
  - 实测旧版 `isMainChat: true` 主会话在客户端未传历史的情况下仍能复述上一轮暗号——所有插件请求与 App 主对话共享同一上下文；并发请求会被上游合并进同一执行上下文，实测两个并发不同模型请求都拿到了合并后的同一段文本，且其中一条 `originClientMessageId` 属于另一请求。
  - 实测旧版轮询 `/v2/messages` 不校验消息归属、`createdAt` 用不等精度微秒字符串比大小、且见到非空文字立即返回——上游先发 `👍`（`isFinal=false`）或开场白片段、隔 30~60 秒才出 `isFinal=true` 正式结果时，旧版会把开场白直接交差或串到上一轮回复与系统主动推送（`asst_proactive`）。
  - 国内站 `new_task` 实测可用：首轮 `target: { type: "new_task", surface: "task_panel" }` 返回 202 顶层平铺的独立 `conversationId`/`taskId`，多轮在同一独立会话延续；插件正确解析顶层平铺与 `data` 包裹两种响应。
- **轮询精确匹配与完成判断**：每次拉当前独立会话最新 50 条（不再误用 `paging.nextCursor` 翻页游标作 `after`），严格按 `originClientMessageId`/`originClientMessageIds` 匹配本轮 assistant 回复；只认 `isFinal == true` 判完成，忽略 `state=completed, isFinal=false` 的中间片段；拿到最终结果后一次性输出干净正文。
- **切档防竞争、核对真实档位与有限重试**：把「核对/切换档位 + 发消息入队」放进同一把 `AccountLock` 串行执行；切档前先 `GET /v1/model-services/selection` 核对上游真实选中档位（不再盲信本地缓存跳过），PUT 后复核一致才发消息；官方档位继续用实测稳定的 Android `PUT model-services/selection`（`type:"official"`），对 5xx/429 最多重试 3 次，400/404/405/422/501 回退国内站实测 200 的 `pricing/model-option`；切档失败明确报错，不再静默用其它模型冒充回答。
- **超时与错误分类修正**：无进展空闲超时从错误的「总耗时 90 秒硬掐断」改为真正按最近进展时间计算的 150 秒，轮询 5xx/429 自动重试（最多连续 5 次）；区分权限/套餐 403（`permission_denied`）与凭据失效（`CREDENTIAL_EXPIRED`），权限 403 不再误报登录过期触发宿主续期，错误文案兼容 `detail` 字段。

### 0.1.1
- 首个国内站独立发布版本（Android 参考协议）。
