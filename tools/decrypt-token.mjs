#!/usr/bin/env node
// 从 DevEco Studio / DevEco CLI 的凭据目录里解出 jwtToken 与 accessToken。
//
// 官方实现的加密链是：随机 KEK（明文存 keys/kek-v1.bin）→ 加密 DEK（token.dek）
// → DEK 加密 access/refresh（auth.json）与 jwtToken（token.enc），AES-256-GCM。
// 所以只要目录可读，就能离线还原，不需要再登录一次。
//
// 用法：
//   node decrypt-token.mjs
//   node decrypt-token.mjs --dir "%APPDATA%\Huawei\DevEcoStudio6.0\deveco-code\v1\config"
//   node decrypt-token.mjs --json
//   node decrypt-token.mjs --bundle [输出文件]   # 生成可导入 Agent2API 的密文配置包
//
// 没有 cryptography 依赖，直接用 Node 自带 crypto。

import { createDecipheriv } from "node:crypto";
import { readFileSync, existsSync, readdirSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

function fail(message) {
  console.error(`[x] ${message}`);
  process.exit(1);
}

function readJson(path) {
  if (!existsSync(path)) fail(`找不到 ${path}`);
  try {
    return JSON.parse(readFileSync(path, "utf8"));
  } catch (error) {
    fail(`${path} 不是合法 JSON：${error.message}`);
  }
}

function b64(value, what) {
  if (typeof value !== "string" || !value) fail(`${what} 缺失`);
  try {
    return Buffer.from(value, "base64");
  } catch {
    fail(`${what} 不是合法 Base64`);
  }
}

// 密文与 authTag 分开存的格式，还原成 GCM 需要的 ciphertext||tag
function decryptGcm(field, key, what) {
  const ciphertext = b64(field.ciphertext ?? field.encryptedDek, `${what}.ciphertext`);
  const iv = b64(field.iv, `${what}.iv`);
  const tag = b64(field.authTag, `${what}.authTag`);
  if (iv.length !== 12) fail(`${what}.iv 长度不是 12`);
  if (tag.length !== 16) fail(`${what}.authTag 长度不是 16`);
  const decipher = createDecipheriv("aes-256-gcm", key, iv);
  decipher.setAuthTag(tag);
  return Buffer.concat([decipher.update(ciphertext), decipher.final()]);
}

function loadDek(configDir) {
  const kekPath = join(configDir, "keys", "kek-v1.bin");
  if (!existsSync(kekPath)) fail(`找不到 ${kekPath}（这个目录没走过官方登录）`);
  const kek = readFileSync(kekPath);
  if (kek.length !== 32) fail(`kek-v1.bin 长度是 ${kek.length}，应为 32`);
  const dekFile = readJson(join(configDir, "token.dek"));
  const dek = decryptGcm(
    { encryptedDek: dekFile.encryptedDek, iv: dekFile.iv, authTag: dekFile.authTag },
    kek,
    "token.dek"
  );
  if (dek.length !== 32) fail(`解出的 DEK 长度是 ${dek.length}，应为 32`);
  return dek;
}

function decodeMaybeJson(value) {
  if (typeof value !== "string") return value;
  try {
    return JSON.parse(value);
  } catch {
    return value;
  }
}

function findDefaultDir() {
  const roots = [];
  if (process.env.APPDATA) roots.push(join(process.env.APPDATA, "Huawei"));
  if (process.env.LOCALAPPDATA) roots.push(join(process.env.LOCALAPPDATA, "Huawei"));
  roots.push(join(homedir(), ".config"));

  for (const root of roots) {
    if (!existsSync(root)) continue;
    for (const name of readdirSync(root)) {
      if (!/DevEco|deveco/i.test(name)) continue;
      const dir = join(root, name, "deveco-code", "v1", "config");
      if (existsSync(join(dir, "token.enc"))) return dir;
    }
  }
  return null;
}

const args = process.argv.slice(2);
let configDir = null;
let asJson = false;
let bundlePath = null;
for (let i = 0; i < args.length; i++) {
  if (args[i] === "--dir") configDir = args[++i];
  else if (args[i] === "--json") asJson = true;
  else if (args[i] === "--bundle") {
    const next = args[i + 1];
    if (next && !next.startsWith("--")) {
      bundlePath = next;
      i++;
    } else {
      bundlePath = "deveco-credential.bundle.json";
    }
  } else fail(`未知参数 ${args[i]}`);
}
configDir ??= findDefaultDir();
if (!configDir) fail("没找到 deveco-code/v1/config，请用 --dir 指定");

const dek = loadDek(configDir);

if (bundlePath) {
  // 只搬运密文，不落明文：插件自己用 kek 解 DEK、再用 DEK 解令牌。
  const bundle = {
    format: "deveco-config-bundle",
    version: 1,
    createdAt: new Date().toISOString(),
    kek: readFileSync(join(configDir, "keys", "kek-v1.bin")).toString("base64"),
    dek: readJson(join(configDir, "token.dek")),
  };
  if (existsSync(join(configDir, "token.enc"))) {
    bundle.token = readJson(join(configDir, "token.enc"));
  }
  if (existsSync(join(configDir, "auth.json"))) {
    const auth = readJson(join(configDir, "auth.json"));
    bundle.auth = auth.deveco ? { deveco: auth.deveco } : auth;
  }
  writeFileSync(bundlePath, JSON.stringify(bundle, null, 2), "utf8");
  console.log(`配置包已写入：${bundlePath}`);
  console.log("在 Agent2API 里选「导入凭据文件」，挑这个 JSON 即可。");
  process.exit(0);
}

let jwt = null;
const tokenEncPath = join(configDir, "token.enc");
if (existsSync(tokenEncPath)) {
  const enc = readJson(tokenEncPath);
  jwt = decryptGcm(enc, dek, "token.enc").toString("utf8");
}

let access = null;
let refresh = null;
const authPath = join(configDir, "auth.json");
if (existsSync(authPath)) {
  const auth = readJson(authPath);
  const deveco = auth.deveco ?? {};
  const accessField = decodeMaybeJson(deveco.access);
  const refreshField = decodeMaybeJson(deveco.refresh);
  if (accessField && typeof accessField === "object") access = decryptGcm(accessField, dek, "auth.json access").toString("utf8");
  if (refreshField && typeof refreshField === "object") refresh = decryptGcm(refreshField, dek, "auth.json refresh").toString("utf8");
}

const result = { configDir, jwtToken: jwt, accessToken: access, refreshToken: refresh };
if (asJson) {
  console.log(JSON.stringify(result, null, 2));
} else {
  console.log(`目录：${configDir}`);
  console.log(`jwtToken：${jwt ?? "(无 token.enc)"}`);
  console.log(`access：${access ?? "(无)"}`);
  console.log(`refresh：${refresh ?? "(无)"}`);
  if (jwt) console.log("\n把上面这串 jwtToken 粘进 Agent2API 的 “粘贴 jwtToken” 即可。");
}
