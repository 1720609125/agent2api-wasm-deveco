#!/usr/bin/env node
// DevEco 登录助手：本机代收官方回调，换出 jwtToken / accessToken。
//
// 为什么需要它：DevEco 的网页登录把 tempToken 用 POST 表单发到 http://localhost:<port>/callback，
// 而 Agent2API 的插件是 WASM（没有 socket），宿主 loopback 又只收 GET query，
// 所以必须有这么一个本机小程序替插件收 POST。
//
// 用法（不需要装依赖，Node 18+ 即可）：
//   node tools/login-helper.mjs
//   # 终端会打印一条 https://cn.devecostudio.huawei.com/console/DevEcoIDE/apply?port=...&appid=1008&code=...
//   # 在浏览器里打开它、登录华为账号、点“允许”
//   # 浏览器显示“登录完成”后，终端会给出 jwtToken（粘到 Agent2API 的「粘贴 DevEco 登录 JWT」）
//
// 可选：
//   --port 10101     指定端口（默认 10101，占用时自动顺延）
//   --appid 1008     DevEco Code；DevEco Studio 是 1001
//   --keep           成功后继续等下一次（默认成功即退出）

import http from "node:http";
import crypto from "node:crypto";

const ORIGIN = "https://cn.devecostudio.huawei.com";
const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 && args[i + 1] ? args[i + 1] : fallback;
};
const APPID = opt("appid", "1008");
const KEEP = args.includes("--keep");
const startPort = Number(opt("port", "10101"));

const hex = (n) => crypto.randomBytes(n).toString("hex");

function form(obj) {
  return Object.entries(obj)
    .map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(v)}`)
    .join("&");
}

function readBody(req) {
  return new Promise((resolve) => {
    let raw = "";
    req.on("data", (chunk) => {
      raw += chunk;
      if (raw.length > 4096) req.destroy();
    });
    req.on("end", () => resolve(raw));
  });
}

function parseForm(raw) {
  const out = {};
  for (const pair of raw.split("&")) {
    if (!pair) continue;
    const i = pair.indexOf("=");
    const k = decodeURIComponent((i < 0 ? pair : pair.slice(0, i)).replace(/\+/g, " "));
    const v = i < 0 ? "" : decodeURIComponent(pair.slice(i + 1).replace(/\+/g, " "));
    out[k] = v;
  }
  return out;
}

function html(title, detail) {
  return `<!doctype html><meta charset="utf-8"><title>${title}</title>
<body style="font:16px/1.7 system-ui;margin:60px auto;max-width:640px">
<h2>${title}</h2><p>${detail}</p></body>`;
}

async function temptokenToJwt(tempToken) {
  // 官方 CLI 是把 tempToken 的第一段（& 之前）拿去换 JWT
  const first = tempToken.split("&")[0];
  const url = `${ORIGIN}/authrouter/auth/api/temptoken/check?${form({
    tempToken: first,
    site: "CN",
    version: "1.0.0",
    appid: APPID,
  })}`;
  // 这个端点明确拒绝 application/json（会 406），只能用 */*
  const res = await fetch(url, { headers: { accept: "*/*" } });
  const text = (await res.text()).trim();
  if (text.split(".").length !== 3) {
    throw new Error(
      `temptoken/check 没返回 JWT（HTTP ${res.status}，响应 ${text.slice(0, 120) || "为空"}）`
    );
  }
  return text;
}

async function jwtToTokens(jwt) {
  // 这个端点必须用 GET：用 POST 会返回误导性的 124002「用户修改的审核状态非法」。
  const res = await fetch(`${ORIGIN}/authrouter/auth/api/jwToken/check`, {
    method: "GET",
    headers: {
      accept: "application/json",
      "accept-language": "zh-CN",
      lang: "zh-CN",
      refresh: "false",
      jwtToken: jwt,
      "user-agent":
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
    },
  });
  const body = await res.json().catch(() => ({}) );
  if (!body?.status || !body?.userInfo?.accessToken) {
    throw new Error(
      `jwToken/check 拒绝了这个 JWT（HTTP ${res.status}）：${body?.message || JSON.stringify(body).slice(0, 120)}`
    );
  }
  return body.userInfo;
}

function report(jwt, info) {
  console.log("\n================ 登录成功 ================");
  console.log(`账号      : ${info.name || "-"}（realName=${info.realName}，地区=${info.nationalCode || "-"}）`);
  console.log(`access    : ${info.accessToken}`);
  console.log(`refresh   : ${info.refreshToken || "-"}`);
  console.log(`jwtToken  : ${jwt}`);
  console.log("\n把上面这行 jwtToken 粘到 Agent2API → 添加账号 → DevEco Code →");
  console.log("「粘贴 DevEco 登录 JWT（可自动续期）」。之后不用再跑这个脚本。");
  console.log("==========================================\n");
}

async function handle(tempToken) {
  console.log(`收到 tempToken（${tempToken.length} 字符），换 JWT…`);
  const jwt = await temptokenToJwt(tempToken);
  console.log("拿到 JWT，换 access…");
  const info = await jwtToTokens(jwt);
  report(jwt, info);
  return true;
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, "http://127.0.0.1");
  if (url.pathname !== "/callback") {
    res.writeHead(404, { "content-type": "text/plain; charset=utf-8" });
    res.end("not found");
    return;
  }
  const fields =
    req.method === "POST" ? parseForm(await readBody(req)) : Object.fromEntries(url.searchParams);
  const tempToken = fields.tempToken || "";
  if (!tempToken) {
    res.writeHead(400, { "content-type": "text/html; charset=utf-8" });
    res.end(html("没拿到 tempToken", "请求里没有 tempToken，可能是直接打开了 /callback。请从登录页正常走一遍。"));
    return;
  }
  try {
    await handle(tempToken);
    res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
    res.end(html("登录完成", "可以关闭这个页面了，回到终端查看 jwtToken。"));
    if (!KEEP) setTimeout(() => process.exit(0), 300);
  } catch (error) {
    console.error("失败：", error.message);
    res.writeHead(502, { "content-type": "text/html; charset=utf-8" });
    res.end(html("换取令牌失败", String(error.message).replace(/</g, "&lt;")));
    if (!KEEP) setTimeout(() => process.exit(1), 300);
  }
});

let port = startPort;
server.on("error", (error) => {
  if (error.code === "EADDRINUSE" && port - startPort < 100) {
    port += 1;
    server.listen(port, "127.0.0.1");
  } else {
    console.error(error.message);
    process.exit(1);
  }
});

server.on("listening", () => {
  const code = hex(16);
  const url = `${ORIGIN}/console/DevEcoIDE/apply?port=${port}&appid=${APPID}&code=${code}`;
  console.log(`\n本机回调已监听：http://127.0.0.1:${port}/callback`);
  console.log("在浏览器里打开下面这条，登录华为账号并点「允许」：\n");
  console.log(url);
  console.log("\n浏览器显示「登录完成」后，这里会打印 jwtToken。Ctrl+C 可随时退出。\n");
});

server.listen(port, "127.0.0.1");
