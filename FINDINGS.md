# DevEco Code 内置模型通道：从二进制和网页里挖出来的东西

对 `@deveco/deveco-code@0.2.6`（windows-x64 包内 `bin/deveco.exe`，Bun 编译）做静态提取，加上对 `cn.devecostudio.huawei.com` 官方登录页脚本（`console/static/index-*.js`、`consent-*.js`）的阅读与实测，得到的结论。内置免费模型（GLM-5.1）不是本地推理，而是走华为 MaaS 网关 —— 所以做成 Agent2API 的 WASM 插卡是可行的，方向是"复刻 HTTPS 通道"。

## 对话通道

| 项 | 值 | 出处 |
|---|---|---|
| 源 | `https://cn.devecostudio.huawei.com` | `Ta.devecoStudio` |
| MaaS 基址 | `https://cn.devecostudio.huawei.com/sse/codeGenie/maas/v2` | `Ta.devecoApiMaaS` |
| 对话路径 | `{基址}/<model>/chat/completions` | 守卫：`pathname.startsWith("/sse/codeGenie/maas/v2/") && pathname.endsWith("/chat/completions")` |
| 非流式改写 | `.../chat/completions` → `.../no-stream/chat/completions` | `body.stream !== true` 时重写 |
| 鉴权头 | `Authorization: Bearer <MaaS access token>` | 内置插件 `loader` |
| 会话头 | `Chat-Id`（随机 UUID 去横线）、`Session-Id`、`lang`、`x-deveco-client` | 内置插件 + 请求头拼装处 |
| 遥测开关 | `X-DevEco-Improvement-Enabled`，仅表示是否同意改进计划，**不是签名** | `pd(state)==="granted"` |
| 区服/合规闸门 | `Vu.checkAccess()` 不过 → HTTP 451 | 客户端侧 |
| 实名闸门 | 未实名 → `Complete HUAWEI real-name authentication...` | `Xm()` |
| 产品准入 | `requireProductAccess()` | 客户端侧 |

**没有私有签名**：真正需要的只有 `Bearer` 令牌加几个头。第三方只要拿到有效令牌，就能直接打这条通道。

## 凭据通道（0.0.2 新增，已实测端点存在）

CLI 的登录/续期代码里，三个端点挂在同一个 console 网关：

| 端点 | 方法 | 参数 | 说明 |
|---|---|---|---|
| `/authrouter/auth/api/temptoken` | GET | 头 `Ide-Port: <port>` | 页面侧用**浏览器会话 Cookie**换 tempToken；插件拿不到 Cookie，用不了 |
| `/authrouter/auth/api/temptoken/check` | GET | query `tempToken`、`site=CN`、`version=1.0.0`、`appid=1008` | tempToken → JWT。**只接受 `Accept: */*`**，给 `application/json` 直接 406 |
| `/authrouter/auth/api/jwToken/check` | POST | 头 `refresh: false\|true`、`jwtToken: <jwt>` | JWT → `{status, userInfo:{accessToken, refreshToken, nationalCode, realName}}`；`refresh:true` 顺带续期 |

CLI 侧的原始实现（`deveco.exe` 内）：

```js
getJwtToken(tempToken)      // temptoken/check，参数 tempToken.split("&")[0]
checkJwtToken(jwt, refresh) // jwToken/check
getUserInfoFromJwt(jwt)     // → accessToken / refreshToken / nationalCode / realName
```

所以 **JWT 就是可续期的母凭据**：插件存下 JWT，过期前调一次 `jwToken/check` 就能换新 access，不需要用户反复粘贴。这就是 0.0.2 的做法。

## 网页登录的落地端点是 localhost

`consent-efd4e863.js`（`/console/DevEcoIDE/apply` 那个页面）读到的完整流程：

```
/console/DevEcoIDE/apply?port=<port>&appid=1008&code=<app 自己的随机 state>
  → GET /authrouter/auth/api/temptoken（头 Ide-Port，带会话 Cookie）→ {tempToken, siteId}
  → 表单 POST http://localhost:<port>/callback   字段：tempToken、siteId、可选 code
  → 浏览器跳 http://localhost:<port>/callback?tempToken=…&siteId=…（非 1004/1005 分支才是直跳）
```

关键点：

- `redirect_uri` 是**本机动态端口**，AGC 没有、也不需要登记服务端回调；
- 服务端**没有**可轮询的 claim 端点，`tempToken` 只出现在 POST 体里；
- 页面里 `appid` 的取值：1008=DevEco Code、1001=DevEco Studio、1004/1005=走实名检查分支、1006=DeviceTool。

这就是为什么插件（no-WASI WASM，无 socket）收不到回调，只能由 `tools/login-helper.mjs` 在本机代收。

## 对比 workswarm-agent2api 的做法

`github.com/1720609125/workswarm-agent2api` 能纯插件网页登录，靠的是两件 DevEco 没有的东西：

1. `redirect_uri=https://aigw.openjiuwen.com/account-kit/callback` —— **厂商自己的 ECS 接回调**，AGC 登记过，不用本机端口；
2. `POST /account-kit/claim`（state + claim_token，202 pending / 200 code）—— **服务端提供认领接口**，插件每 2 秒轮询一次就拿到授权码。

它的 `login.start / login.poll` 结构可以照搬，但 DevEco 既没有服务端回调，也没有 claim，所以那套在这里跑不通；替代方案就是本机助手。

## 实测记录（无账号环境下能确认的部分）

- `GET /console/DevEcoIDE/apply?port=10101&appid=1008&code=test` → **200**，页面正常，说明授权页可用；
- `/auth/device/code`、`/codeGenie/auth/device/code`、`/codeGenie/cli/auth/device/code`、`/authrouter/auth/api/device/code` → 302 或 `401 {"code":124002,"message":"用户修改的审核状态非法"}`，**设备码端点不在这些路径上**（124002 是这台 console 网关对无效请求的统一回复，对 jwToken/check 传垃圾 JWT 也是它）；
- `oauth-login.cloud.huawei.com/oauth2/v3/device/code`：`client_id=1008` → `parameter invalid`（DevEco Code 没开设备码授权）；`client_id=1001` → 正常发码，但那是 DevEco Studio 的受众，不能假定 MaaS 认；
- `temptoken/check` 传假 token → HTTP 200 + 空 body；`jwToken/check` 传假 JWT → 401 + 124002。

## 还差的两件事

1. **`<model>` 段的取值**：静态字符串里没找到。`tools/capture.py` 抓一次真实对话就能看到；插件里模型名会直接拼进 URL，改模型名即可。
2. **实名 + 产品准入**：客户端有这两道闸门，第三方只带令牌会不会放行，只能真账号验证。JWT 换出来的 `realName` 会一起显示在账号卡片上。

## 网页登录的转机：appid 分支差异（0.0.3）

`consent-efd4e863.js` 里的判定是 `"1004"!==appid && "1005"!==appid && (...)`：

| appid | 产品位 | 回跳 |
|---|---|---|
| 1008 | DevEco Code | `fetch(POST, http://localhost:<port>/callback, 表单 tempToken+siteId)` |
| **1004** | **DevEco Studio（IDE 入口，默认标签）** | `window.location.href = "http://localhost:<port>/callback?tempToken=…&siteId=…"` |
| 1005 | QuickApp IDE | 同 1004（GET） |

1004/1005 还会先查实名，未实名跳 `developer.huawei.com/consumer/<lang>/verified/enrollment`。
所以用 1004：tempToken 落在地址栏，宿主能捕获就自动回调，捕获不到就粘一次 URL —— 不依赖本机助手，也不需要服务端 claim。

宿主侧对应参数是根参数 `callback_url`（`http://127.0.0.1:<port>`，插件可 `set_path`），
以及 `login_ui.captureCallback / manualCallback / callbackInput:"url"`；没有 `callback_url` 时插件退回 10101 端口。

未验证：1004 换出的 access 是否被 codeGenie MaaS 直接接受（产品位可能不同）；需要真账号跑一次对话确认。

## 边界

- 华为账号的私有通道，unofficial；有 ToS 与封号风险，`verified` 必须保持 `false`。
- 免费额度约 50 次/分/账号、高峰排队，不能当无限 API。
- 实名与产品准入是硬门槛，不是技术问题。

## 官方 Studio 插件里的真实登录链（拆 deveco-code-plugin-26.0.1.450 得到）

包来源：`deveco-code-plugin-26.0.1.450.zip`（555 MB，含 `lib/deveco-code-installer.jar`、`CodeChat.jar`、`codegenie-common-*.jar`）。

**Studio 侧根本不走 URL 授权页。** `org.deveco.code.login.TokenManager` 直接读 IDE 的
`com.huawei.deveco.common.bean.LoginAccount`：

```java
getAccountToken()  -> LoginAccount.getToken()        // 当 jwtToken 用
getAccessToken()   -> LoginAccount.getAccessToken()  // 当 access 用
```

`DevEcoToolWindowFactory.writeAuthJson()` 把它们交给 `CliTokenBridge.saveAuth()`，
写进 Studio 系统目录下的 `deveco-code/v1/{config,data}`：

- `data/auth.json` → `deveco { type:"oauth", access:<密文>, refresh:<密文>, expires, isRealName }`
- `config/token.enc` → `jwtToken` 的密文
- `config/token.dek` + `config/keys/kek-v1.bin` → **KEK 是明文随机 32 字节**，AES-256-GCM 逐层解开即可

也就是说：**Studio 的 AI 登录 = IDE 里已登录的华为账号，它把同一份凭据抄给 CLI 用**，中间没有
`temptoken/check`，也没有 `jwToken/check`。CLI 的 tempToken→JWT→jwToken/check 只是
"没有 IDE 时"的独立入口。

**聊天请求的鉴权也不同**：`CodeChat` 的 `RequestUtil.getHeaders()` 直接
`headers.put("authorization", TokenManager.getAccessToken())`（**裸 access，无 `Bearer ` 前缀**），
走 `wss://cn.devecostudio.huawei.com/ws/codeGenie/harmonyChat`；
CLI 走 maas 时才用 `Authorization: Bearer <jwToken/check 换出的 access>`。

**准入闸门写死在代码里**：

```java
RESPONSE_CODE_NOT_WHITELIST     = "4050"
RESPONSE_CODE_WHITELIST_REVIEW  = "4051"
```

配合网关统一返回的 `124002 用户修改的审核状态非法`，说明 DevEco Code 的 AI 权限是**按账号审核/白名单**下发的，
不是"令牌格式不对"。

### 对插件的含义

- URL 授权页（1004）签的 tempToken 换出的 JWT 属于 Studio 身份，`jwToken/check` 按 Code 身份拒绝；
  拿它当 Bearer 打 maas 也会被拒。四条策略都撞在同一堵墙上。
- 真正能过的是 **IDE 的 access token**（Studio 里直接塞 `authorization`）或 **CLI 的 jwtToken**（1008 的本机 POST 才发）。
- 所以出现两条可行路径：
  1. 装 Studio → 登录 → 插件写出 `token.enc` → `tools/decrypt-token.mjs` 解出 jwtToken / access → 粘进 Agent2API；
  2. 跑 `tools/login-helper.mjs`（1008 页面 POST 到 127.0.0.1）→ 拿 CLI 的 jwtToken。

### token.enc 解密格式

```text
kek   = keys/kek-v1.bin                         (32B 明文)
dek   = AES-256-GCM(token.dek.encryptedDek, kek, iv=token.dek.iv, tag=token.dek.authTag)
jwt   = AES-256-GCM(token.enc.ciphertext,     dek, iv=token.enc.iv,     tag=token.enc.authTag)
access= AES-256-GCM(auth.json.deveco.access 里的 ciphertext, dek, iv, authTag)
```

## 0.0.9 的两个实锤修正（用官方 TUI 0.2.6 真账号验证）

装官方 `@deveco/deveco-code@0.2.6` 后跑 `deveco providers login`，30 秒登录成功（`isRealName=true`）。
拿它的 `~/.config/deveco/token.enc`（KEK 明文，直接可解）里的 JWT 做对照，发现之前所有 401 的真因不是身份：

1. **`jwToken/check` 必须用 GET**。官方 `requestAuth()` 走的是 `g.get(url, {headers})`，
   头里带 `refresh` / `jwtToken`。我们 0.0.8 一直用 POST，网关统一回
   `401 {"code":124002,"message":"用户修改的审核状态非法"}`——这句是拿 POST 打 GET 路由的兜底错误。
   改 GET 后同一个 JWT 立刻返回 `status=true` + `userInfo.accessToken`。
2. **对话路径不带模型段**：真实是
   `POST /sse/codeGenie/maas/v2/chat/completions`，模型只放请求体 `model` 字段。
   带 `<model>` 路径段（0.0.8 的写法）会 404 `{"message":"Not Found"}`。
   实测 `GLM-5.3` 返回正常 SSE 增量。

模型目录（modelConfig，2026-12）实际是：
`DeepSeek-V4.1-Flash-1017`、`GLM-5.3`、`Qwen3_5_397B_A17B_w8a8_single`。

所以 0.0.9 = GET + 正确路径；URL 授权页那条链也应该能通了（同一个 GET 换票）。

## 0.0.23：官方 TUI 0.2.6 实跑抓包（2026-12-17，Windows）

在本地 Windows 装官方 `@deveco/deveco-code@0.2.6`，浏览器 OAuth 登录 + `deveco providers consent --accept` 后，
用 `deveco run "..."` 真跑通对话（`deveco run` 直连时模型正常回复）。另起本地 Node MITM 代理
（`HTTPS_PROXY=http://127.0.0.1:8899` + `NODE_EXTRA_CA_CERTS=<自签 CA>`）抓到完整请求。

### 对话请求（`POST /sse/codeGenie/maas/v2/chat/completions`）

实际发出的头（按抓包顺序，值已脱敏）：

```text
Authorization: Bearer <access>
Chat-Id: 4959bbfb38c04a339ede0caeb3e59912
Content-Type: application/json
Session-Id: ses_d7ca73399ffeBfCdvVGtJZgXlG
User-Agent: deveco/0.2.6 ai-sdk/provider-utils/4.0.23 runtime/bun/1.4.2
X-DevEco-Improvement-Enabled: false
lang: en
x-deveco-client: cli
x-deveco-project: 009cdd939f4332863c678965a2ca66c92a2f5fbe
x-deveco-request: msg_28358d51e001p7wcJrAmAirAz4
x-deveco-session: ses_d7ca73399ffeBfCdvVGtJZgXlG
Connection: keep-alive
Accept: */*
Host: cn.devecostudio.huawei.com
Accept-Encoding: gzip, deflate, br, zstd
Content-Length: <n>
```

要点：

- **没有 `Accept: text/event-stream`**，官方是 Bun fetch 默认的 `Accept: */*`。
- **对话 UA 不是 `deveco/0.2.6`**，而是 `deveco/0.2.6 ai-sdk/provider-utils/4.0.23 runtime/bun/1.4.2`
  （ai-sdk 在默认 UA 后追加；`runtime/bun/1.4.2` 是官方编译用 Bun 版本）。
- **`x-deveco-request` 是用户消息 ID `msg_...`，不是 userId**（源码 `e.user.id` 里的 `user` 是 user message）。
- **`x-deveco-project`** 是 40 位 hex（官方项目首次打开时生成并写入 db；不是目录 sha1）。
- 会话/消息 ID 结构：前缀 + 12 位小写 hex + 14 位 base62，共 26 位（`ses_` / `msg_` 整个 ID 30 位）。
  例：`ses_d7ca73399ffeBfCdvVGtJZgXlG`、`msg_28358d51e001p7wcJrAmAirAz4`。
- `x-deveco-client: cli`（源码 `process.env.DEVECO_CLIENT ?? "cli"`）。

### 对话复用（实测两轮 + 续聊）

- 同一进程、同一会话里的两个请求（`small=true` 标题生成 + `small=false` 正式回答）：
  同一个 `Session-Id`、同一个 `Chat-Id`（`4959bbfb…`），但各自有新的 `x-deveco-request: msg_…`。
- 新起一个 `deveco run -s <同一 session>` 进程续聊：
  `Session-Id` 不变（`ses_d7ca73399ffeBfCdvVGtJZgXlG`），`Chat-Id` 换成了新的随机 UUID
  （`b41f5269e5b94c9784b7863268841e09`）。
  → `Chat-Id` 是进程内按 sessionID 缓存的 `Map<sessionID, uuid>`（Vh），进程重启即换；`Session-Id` 才是持久的会话键。
- 官方每轮请求体都是全量 `messages`（system prompt + 工具 + 历史），服务端靠 `Session-Id` 续状态。

### 其他端点（抓包）

- `exitSessionQueue`：`POST /sse/codeGenie/exitSessionQueue?modelId=DeepSeek-V4.1-Flash-1017`，
  头只有 `Authorization` / `Chat-Id`（同会话） / `Content-Type` / `Session-Id` /
  `User-Agent: deveco/0.2.6` / `Accept: */*`，body 为空（`Content-Length: 0`）；
  没有 `x-deveco-session` / `x-deveco-task`。
- `modelConfig`：`GET /codeGenie/modelConfig?localVersion=0&pluginVersion=CLI.0.2.6`，头
  `Authorization: Bearer <access>` / `Content-Type: application/json` / `User-Agent: deveco/0.2.6` / `Accept: */*`；
  无 `lang`、无 `Chat-Id`。
- `queryUsageQuota`（源码）：`Authorization` / `Content-Type: application/json` / `Chat-Id`（每次随机 UUID 去横线） / `lang: en`，
  body `{}`，UA 走默认 `deveco/0.2.6`。
- `trace/upload`：`POST /codeGenie/cli/trace/upload`，头
  `Authorization: <裸 access，无 Bearer>` / `Content-Type` / `deviceid: <32 hex>` / `sender: deveco-code` / UA `deveco/0.2.6`，
  body 是 `[{"action":"DevEcoCodeSession","detail":"<JSON 字符串>"}]`（插件不上报）。
- 官方 0.2.6 启动时会先 `GET modelConfig`（models 目录），每个会话建 `session`（id `ses_…`）和 `message`（id `msg_…`）。

### 0.0.23 的改动

- `Session-Id` / `x-deveco-session` 从 32 位 hex UUID 改为官方 `ses_` + 26 位（同一对话稳定）。
- `Chat-Id` 保持每对话稳定的 32 位 UUIDv4 去横线（官方为进程内随机缓存；插件无进程概念，保持稳定）。
- `x-deveco-request` 从 JWT userId 改为每轮随机生成的 `msg_` + 26 位消息 ID。
- 对话 `User-Agent` 改为 `deveco/0.2.6 ai-sdk/provider-utils/4.0.23 runtime/bun/1.4.2`；`Accept` 改为 `*/*`；加 `x-deveco-project`（固定 40 位 hex）。
- `exitSessionQueue` 去掉 `x-deveco-session` / `x-deveco-task`，body 改空；`modelConfig` / `queryUsageQuota` 的 UA 统一为 `deveco/0.2.6`、`Accept: */*`。

## 0.0.24：修复 classify 返回非法 ErrorClass（issue #4，2026-12-20）

- 现象（issue #4）：上游非 2xx 时客户端只拿到 HTTP 502 `plugin_response_started`，提示 `插件返回的错误分类无法解析：unknown variant 'transient'`；401 报 `unknown variant 'auth'`、429 报 `'rate_limit'`。
- 根因：`classify` 返回自定义 kind（`auth` / `rate_limit` / `unsupported` / `bad_request` / `transient` / `unknown`），而宿主把结果直接反序列化为 `provider-protocol` 的 `ErrorClass`——带 `#[serde(tag = "kind", rename_all = "snake_case")]` 的封闭枚举，只有 `quota_limited` / `token_expired` / `content_blocked` / `fatal` 四档。每次分类都会解析失败，宿主退化为 `Fatal` 并覆盖上游文案：401 不刷新令牌、429 不冷却换号。
- 修复：`classify` 改为四档合法 `ErrorClass`——401/403 → `token_expired`；429 → `quota_limited`（带 `reset_at` / `upstream_code`）；内容策略命中 → `content_blocked`；其余 4xx/5xx → `fatal`（5xx 重试由宿主通用退避兜底）。`forward` 的 401/429 错误文案附带上游 snippet，并从上游 JSON 提取业务码写入 `Error.upstream_code`。
- 补单测 `classify_emits_only_closed_error_class_kinds`，`cargo test --lib` 10 项全过。

## 0.0.25：对齐官方 0.2.6 system 提示词（2026-12-26）

- 此前插件原样透传宿主的 `messages`，上游能看到 Claude Code / Codex / Cursor / DeepSeek Harness 等第三方 system prompt。
- 从 Windows 版 `@deveco/deveco-code@0.2.6` 的 `deveco.exe` 里提取到 build agent 的官方系统提示词（UTF-16LE 常量）：
  - `You are DevEco Code, an interactive CLI tool...`，14454 字；
  - `# ArkTS / ArkUI codegen rules`，13405 字；
  - 两者以 `\n` 拼接，共 27860 字，SHA-256 `baee23faaaf2d235f48b273c209add644a040f5d1d25b64557309a62a3a0d092`。
- 验证方式：在 Windows 上给官方 TUI 配一个本机 `mock/test` provider（`deveco.jsonc` + 本地 HTTP mock 服务，不碰华为登录），运行 `deveco run -m mock/test "回复数字1"`，抓到完整请求体：
  - `messages[0]` 为 `system`，总长 31741 字；
  - 前 27860 字与上面两段拼接逐字一致（哈希相同）；
  - 27860 字之后是官方 TUI 运行时追加的 `You are powered by the model named test...`、`<env>`（工作目录 / git / Platform: win32 / 日期）、`<available_skills>`（5 个本机技能）和 turn 标记说明；
  - 第二个对话 body 总长 60315 字，含 16 个 tools；用户消息尾部带本轮 `[turn_xxxxxx]` 标记。
- 插件实现：`OFFICIAL_SYSTEM_PROMPT` 常量内嵌 27860 字静态模板；`align_official_messages` 删除客户端所有 `system` / `developer` 消息，在 `messages[0]` 写入唯一一条官方 `system`，保留 `user` / `assistant` / `tool` 与 `tools` 定义。
- 会话键改为在替换之后计算：同一对话即使来自不同宿主、宿主 system prompt 变化，也保持同一个 `Session-Id`；替换前升级的旧对话会换一次新 `Session-Id`。
- 不伪造官方动态段（模型行 / `<env>` / `<available_skills>` / turn 标记）：这些是官方 TUI 读取本机后生成的，插件没有等价环境，伪造反而会与真实设备画像冲突。
- 补单测 `official_system_prompt_matches_deveco_tui_0_2_6`、`host_systems_are_replaced_by_official_template`、`conversation_key_is_stable_across_host_system_prompts`，`cargo test --lib` 13 项全过。
