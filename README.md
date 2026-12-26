# agent2api-wasm-deveco

Unofficial [Agent2API](https://agent2api.dev/) provider plugin for **DevEco Code**（华为 codeGenie MaaS）。Rust → `wasm32-unknown-unknown`，no-WASI，只访问 `cn.devecostudio.huawei.com`。

> 非官方插件，`verified: false`。仅支持中国大陆实名华为账号（`siteId=1`）。存在 ToS 与账号风控风险，请低频、单账号使用。

## 安装

Agent2API → 插件 → 从 GitHub 仓库安装：

```text
1720609125/agent2api-wasm-deveco
```

或从 [Releases](https://github.com/1720609125/agent2api-wasm-deveco/releases) 下载：

```text
agent2api-wasm-deveco-0.0.25-wasm32-unknown-unknown.zip
```

本地安装：插件 → 更多 → 从文件安装。

Gitee 独立仓库：https://gitee.com/agentmax/agent2api-wasm-deveco

国内网络可订阅 Gitee 自定义插件源（已收录本插件）：

```text
https://gitee.com/agentmax/agent2api-plugin-source/raw/master/catalog.json
```

## 功能

- **对话**：DevEco Code 的 OpenAI 兼容 SSE 通道，模型放请求体 `model` 字段。按官方 0.2.6 实测对齐：`Session-Id` / `x-deveco-session` 用 `ses_` + 26 位（12 位 hex + 14 位 base62，同一对话稳定），`Chat-Id` 用 32 位无连字符 UUIDv4，`x-deveco-request` 每轮带 `msg_` + 26 位的用户消息 ID，`x-deveco-project` 带 40 位 hex 项目 ID。
- **官方 system 模板**：客户端发来的 `system` / `developer` 提示词全部丢弃，统一替换为 DevEco Code TUI 0.2.6（build agent）的静态官方模板：`You are DevEco Code...`（14454 字）+ `# ArkTS / ArkUI codegen rules`（13405 字），共 27860 字，SHA-256 `baee23faaaf2d235f48b273c209add644a040f5d1d25b64557309a62a3a0d092`。只保留客户端的 `user` / `assistant` / `tool` 消息与 `tools` 定义；`Session-Id` 按替换后的官方 system + 首条 user 计算，客户端提示词变化不会换会话。
- **模型目录**：添加首个账号后自动刷新；`models.list` 首次读取也会拉远程目录并按账号缓存 24 小时。接口失败时保留内置三条。
- **额度**：账号页可查 DevEco 的 24 小时共享 Token 池，显示剩余 / 总量、`有效期 24 小时` 与重置倒计时。
- **登录**：四个入口并排——华为账号网页登录、粘贴 JwtToken（自动续期）、粘贴 AccessToken（一次性）、导入凭据文件（明文 JSON / 密文配置包）。

## 模型

| 模型 ID | 上下文 | 输出 | 输入 | 工具调用 |
|---|---:|---:|---|---|
| `DeepSeek-V4.1-Flash-1017`（别名 `DeepSeek-V4.1-Flash-DevEco`） | 1,048,576 | 131,072 | 文本 / 图片 / 视频 | 支持 |
| `GLM-5.3`（别名 `GLM-5.3-DevEco`） | 170,000 | 32,000 | 文本 | 支持 |
| `Qwen3_5_397B_A17B_w8a8_single`（别名 `Qwen3.5-397B-DevEco`） | 32,768 | 8,192 | 文本 / 图片 | 不支持 |

模型目录请求 `GET /codeGenie/modelConfig?localVersion=0&pluginVersion=CLI.0.2.6`，以服务端实际返回为准。

## 额度

`usage.query` 调用：

```text
POST https://cn.devecostudio.huawei.com/sse/codeGenie/queryUsageQuota
Authorization: Bearer <access>
Content-Type: application/json
Chat-Id: <32 位无连字符 UUID>
lang: en

{}
```

- 用 access token，不能直接用 JWT：JWT 过长会触发网关 header 1000 字符限制。
- 返回 `userHourly.enabled` 时按 24 小时窗口展示；`periodHours` 作为有效期，`nextResetTime` 转成 `resetsAt` 毫秒时间戳供界面显示倒计时。
- 官方响应里的 `usage` 是按模型名展开的 map，但各条目数值相同，是账号级共享池，不是每个模型各一份。
- 实测当前测试账号返回 `total=500000000`、`remaining=499884054`、`used=115946`；额度以接口实时返回为准。

## 登录

### 推荐：粘贴官方 TUI 的 JWT

官方 DevEco Code TUI 用 `appid=1008` 完成浏览器回调，并把凭据写在本地：

```powershell
npm install -g @deveco/deveco-code
deveco providers login -p deveco
```

登录成功后，用仓库里的脚本解密 `token.enc`：

```powershell
node tools/decrypt-token.mjs --dir "$env:USERPROFILE\.config\deveco" --json
```

把输出里的 `jwtToken` 粘进 Agent2API 的“粘贴 DevEco 登录 JWT”。插件会 `GET jwToken/check` 换 access 并在过期前续期。

### 导入凭据文件

添加账号时选「导入凭据文件」，可以**选择文件**，也可以直接把内容粘进输入框。支持两种文件：

1. **明文 JSON**：`node tools/decrypt-token.mjs --json > deveco-credential.json`，字段为 `jwtToken` / `accessToken` / `refreshToken`；
2. **密文配置包**（推荐，磁盘上不落明文令牌）：

```powershell
node tools/decrypt-token.mjs --bundle deveco-credential.bundle.json
```

配置包里是官方 `deveco-code/v1/config` 的 `kek` / `token.dek` / `token.enc` / `auth.json` 密文，插件在本地用 AES-256-GCM 逐层解开。带 `jwtToken` 时自动续期；只有 `access` 时按一次性账号导入（约 30 分钟）。

文件通道只收文本（≤256 KiB），不支持二进制；官方加密的 `auth.json` 单独导入解不开，会提示改用 `--bundle`。

### 备选：粘贴 access token

只适合临时验证。没有续期凭据，约 30 分钟后失效。

### 网页登录（实验）

插件内的 `appid=1004` 网页登录只是备用入口：1004 的回跳是 GET，`tempToken` 会留在地址栏，便于宿主捕获或手工粘贴。1008 的回跳是表单 POST，WASM 沙箱收不到，所以 1008 只能靠官方 TUI / 本机助手。

## 协议

官方 DevEco Code TUI 0.2.6 实测抓包（2026-12-17，Windows，本地 MITM）：

```text
POST https://cn.devecostudio.huawei.com/sse/codeGenie/maas/v2/chat/completions
Authorization: Bearer <access>
Chat-Id: <32 位无连字符 UUIDv4，同进程同会话复用>
Content-Type: application/json
Session-Id: ses_xxxxxxxxxxxxYYYYYYYYYYYYYY
User-Agent: deveco/0.2.6 ai-sdk/provider-utils/4.0.23 runtime/bun/1.4.2
X-DevEco-Improvement-Enabled: false
lang: en
x-deveco-client: cli
x-deveco-project: <40 位 hex 项目 ID>
x-deveco-request: msg_xxxxxxxxxxxxYYYYYYYYYYYYYY
x-deveco-session: ses_xxxxxxxxxxxxYYYYYYYYYYYYYY
Accept: */*

{"model":"<id>","max_tokens":131072,"thinking":{"type":"enabled"},"reasoning_effort":"high","messages":[...],"stream":true,"stream_options":{...}}
```

- 模型只放 body 的 `model` 字段，**路径不带模型段**；带 `/v2/<model>/...` 会 404。
- 官方 system：TUI 抓包 `messages[0]` 的 27860 字静态模板（`You are DevEco Code...` + `# ArkTS / ArkUI codegen rules`）逐字固定；其后由官方 TUI 运行时追加的模型行、`<env>`、`<available_skills>` 与 turn 标记属于本机环境信息，插件不伪造，只发送静态模板。宿主的 `system` / `developer` 消息不会被转发。
- 会话复用：`Session-Id`（= `x-deveco-session`）跨轮次、跨进程稳定；`Chat-Id` 是进程内按 sessionID 缓存的随机 UUIDv4，重启进程续聊同一 `Session-Id` 时会换新 `Chat-Id`；`x-deveco-request` 每轮是新的 `msg_` 消息 ID（不是 userId）。
- 释放队列：`POST /sse/codeGenie/exitSessionQueue?modelId=<model>`，只带 `Authorization` / `Chat-Id` / `Content-Type` / `Session-Id` / `User-Agent: deveco/0.2.6`，body 为空。
- 续期：`GET /authrouter/auth/api/jwToken/check`（头 `refresh`、`jwtToken`），POST 会 401 / `124002`。
- 模型目录：`GET /codeGenie/modelConfig?localVersion=0&pluginVersion=CLI.0.2.6`，`Authorization: Bearer <access>`、`User-Agent: deveco/0.2.6`、`Accept: */*`。
- 额度：`POST /sse/codeGenie/queryUsageQuota`，`Chat-Id` 每次都换新，`lang: en`，body `{}`。
- 错误分类：`classify` 严格返回 provider-protocol 的 `ErrorClass`（`token_expired` / `quota_limited` / `content_blocked` / `fatal` 四档）；401/403 触发刷新令牌重试，429 交给宿主冷却换号，上游错误原文与 `upstream_code` 原样透传。
- 官方还有 `POST /codeGenie/cli/trace/upload`（`Authorization: <裸 access，无 Bearer>`、`deviceid`、`sender: deveco-code`），插件不上报。

## 编译

```bash
rustup target add wasm32-unknown-unknown
bash tools/build.sh
```

产物在 `dist/`：`agent2api-wasm-deveco-<version>-wasm32-unknown-unknown.zip` 与 `.sha256`。

## 目录

| 文件 | 作用 |
|---|---|
| `src/lib.rs` | WASM 插件：manifest、登录、续期、模型目录、额度、系统提示词对齐、SSE 透传 |
| `src/deveco_system.txt` | 官方 DevEco Code TUI 0.2.6 build agent 基础提示词（14454 字） |
| `src/deveco_arkts_rules.txt` | 官方 ArkTS / ArkUI codegen rules（13405 字） |
| `pack.json` / `wasm.json` | Agent2API 清单与能力声明 |
| `assets/logo.png` | 官方 DevEco Code 图标 |
| `tools/decrypt-token.mjs` | 解密官方 TUI 的 `token.enc` / `auth.json`；`--bundle` 生成可导入的密文配置包 |
| `tools/login-helper.mjs` | 本机 10101 收 1008 POST 回调的零依赖助手 |
| `tools/build.sh` | 编译 + 打包 |
| `FINDINGS.md` | 逆向记录与实测结论 |

## 风险

- 华为账号私有通道，非官方客户端；TLS / 出口 IP / 行为节奏仍可能与官方不同。
- 官方文章写的是单账号每分钟 50 次请求；高峰可能排队。
- 不做签到、不做多账号自动轮换；`verified` 保持 `false`。
- 额度是账号级共享池，不是每模型独立额度。

## License

MIT
