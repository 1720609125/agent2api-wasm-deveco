# agent2api-wasm-deveco

Unofficial [Agent2API](https://agent2api.dev/) provider plugin for **DevEco Code**（华为 codeGenie MaaS）。Rust → `wasm32-unknown-unknown`，no-WASI，只访问 `cn.devecostudio.huawei.com`。

> 非官方插件，`verified: false`。仅支持中国大陆实名华为账号（`siteId=1`）。存在 ToS 与账号风控风险，请低频、单账号使用。

## 安装

Agent2API → 插件 → 从 GitHub 仓库安装：

```text
1720609125/agent2api-plugin-deveco
```

或从 [Releases](https://github.com/1720609125/agent2api-plugin-deveco/releases) 下载：

```text
agent2api-wasm-deveco-0.0.14-wasm32-unknown-unknown.zip
```

本地安装：插件 → 更多 → 从文件安装。

Gitee 独立仓库：https://gitee.com/agentmax/agent2api-plugin-deveco

国内网络可订阅 Gitee 自定义插件源（已收录本插件）：

```text
https://gitee.com/agentmax/agent2api-plugin-source/raw/master/catalog.json
```

## 模型

| 模型 ID | 上下文 | 输出 | 输入 | 工具调用 |
|---|---:|---:|---|---|
| `DeepSeek-V4.1-Flash-1017`（别名 `DeepSeek-V4.1-Flash-DevEco`） | 1,048,576 | 131,072 | 文本 / 图片 / 视频 | 支持 |
| `GLM-5.3`（别名 `GLM-5.3-DevEco`） | 170,000 | 32,000 | 文本 | 支持 |
| `Qwen3_5_397B_A17B_w8a8_single`（别名 `Qwen3.5-397B-DevEco`） | 32,768 | 8,192 | 文本 / 图片 | 不支持 |

模型目录会在登录后请求 `GET /codeGenie/modelConfig` 动态刷新；失败时回退到以上三条。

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

### 备选：粘贴 access token

只适合临时验证。没有续期凭据，约 30 分钟后失效。

### 网页登录（实验）

插件内的 `appid=1004` 网页登录只是备用入口：1004 的回跳是 GET，`tempToken` 会留在地址栏，便于宿主捕获或手工粘贴。1008 的回跳是表单 POST，WASM 沙箱收不到，所以 1008 只能靠官方 TUI / 本机助手。

## 协议

```text
POST https://cn.devecostudio.huawei.com/sse/codeGenie/maas/v2/chat/completions
Authorization: Bearer <access>
Content-Type: application/json
lang: en
Chat-Id / Session-Id / x-deveco-session / x-deveco-client: cli
User-Agent: deveco/0.2.6
```

- 模型只放 body 的 `model` 字段，**路径不带模型段**；带 `/v2/<model>/...` 会 404。
- 续期：`GET /authrouter/auth/api/jwToken/check`（头 `refresh`、`jwtToken`），POST 会 401 / `124002`。
- 模型目录：`GET /codeGenie/modelConfig?localVersion=0&pluginVersion=CLI.0.2.6`。

## 编译

```bash
rustup target add wasm32-unknown-unknown
bash tools/build.sh
```

产物在 `dist/`：`agent2api-wasm-deveco-<version>-wasm32-unknown-unknown.zip` 与 `.sha256`。

## 目录

| 文件 | 作用 |
|---|---|
| `src/lib.rs` | WASM 插件：manifest、登录、续期、模型目录、SSE 透传 |
| `pack.json` / `wasm.json` | Agent2API 清单与能力声明 |
| `assets/logo.png` | 官方 DevEco Code 图标 |
| `tools/decrypt-token.mjs` | 解密官方 TUI 的 `token.enc` / `auth.json` |
| `tools/login-helper.mjs` | 本机 10101 收 1008 POST 回调的零依赖助手 |
| `tools/build.sh` | 编译 + 打包 |
| `FINDINGS.md` | 逆向记录与实测结论 |

## 风险

- 华为账号私有通道，非官方客户端；TLS / 出口 IP / 行为节奏仍可能与官方不同。
- 免费额度约 50 次/分钟/账号，高峰可能排队。
- 不做多账号轮换、不做额度/签到；`verified` 保持 `false`。

## License

MIT
