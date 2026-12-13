# mitmproxy addon：抓 DevEco Code 的两样东西
#
#   1. 对话请求的完整路径 —— 确认 /sse/codeGenie/maas/v2/<model>/ 里那段到底是什么
#   2. 华为 ID 的登录跳转 —— authorize URL 与 client_id，用来做 OAuth
#
# 用法：
#   pip install mitmproxy
#   mitmdump -s tools/capture.py -p 8080
#   # 另开终端：Windows 上把 deveco 的流量指过来
#   set HTTPS_PROXY=http://127.0.0.1:8080
#   deveco serve
#   然后在 DevEco Code 里发一句话，或执行 deveco auth logout / login
#
# 登录相关：`deveco auth login` 会直接打印一行 `Go to: <verification_uri_complete>`
# 和 `Enter code: <user_code>`，把那行 URL 一起记下来 —— 它决定设备码登录的 base。
#
# 证书：先把 ~/.mitmproxy/mitmproxy-ca-cert.cer 装进「受信任的根证书」，
# Bun 走系统证书库；不装会看到 TLS 握手失败。

from mitmproxy import http

HOSTS = ("cn.devecostudio.huawei.com", "accounts.huawei.com", "developer.huawei.com", "oauth")


def _interesting(host: str) -> bool:
    return any(h in host for h in HOSTS)


def request(flow: http.HTTPFlow) -> None:
    if not _interesting(flow.request.pretty_host):
        return

    url = flow.request.pretty_url
    print("\n=== REQUEST", flow.request.method, url)

    keep = ("authorization", "chat-id", "session-id", "lang", "content-type", "user-agent")
    for name, value in flow.request.headers.items():
        if name.lower() in keep:
            if name.lower() == "authorization":
                value = value[:24] + "…(" + str(len(value)) + " chars)"
            print(f"  {name}: {value}")

    if flow.request.content:
        try:
            text = flow.request.get_text()
        except Exception:
            return
        if text:
            body = text[:1200]
            print("  body:", body.replace("\n", " ")[:1200])


def response(flow: http.HTTPFlow) -> None:
    if not _interesting(flow.request.pretty_host):
        return
    # 只在登录/授权页上提示，避免把整段对话流刷屏
    ctype = flow.response.headers.get("content-type", "")
    if "text/html" in ctype and ("login" in flow.request.path or "oauth" in flow.request.path):
        print("=== RESPONSE", flow.response.status_code, flow.request.pretty_url, ctype)
        print("  location:", flow.response.headers.get("location", "-"))
