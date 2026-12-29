"""把同一個請求送給 Django 和 Rust，狀態碼、內容和重要標頭都要逐字相同。只送 GET／HEAD 和會被拒絕的請求。

兩邊要用同一份資料：先執行 scripts/copy-dev-data.sh。
"""
import collections
import concurrent.futures
import http.client
import json
import os
import sys
import urllib.parse

MINE = os.environ.get("BASE_URL", "http://127.0.0.1:18090")
# 直接問 Django 容器才看得到 X-Hub-Head（Nginx 會用掉它）；沒有指定時經過 Nginx。
THEIRS = os.environ.get("REFERENCE_URL", "http://127.0.0.1:18080")
HEADERS = ["content-type", "cache-control", "x-content-type-options", "referrer-policy", "cross-origin-opener-policy",
           "cross-origin-resource-policy", "allow"]
ARTICLES = "/api/public/articles/"


def ask(base, method, path, headers):
    url = urllib.parse.urlsplit(base)
    connection = http.client.HTTPConnection(url.hostname, url.port, timeout=30)
    try:
        connection.request(method, path, headers={"Host": "localhost:18080", **headers})
        response = connection.getresponse()
        return response.status, {name: response.getheader(name) for name in HEADERS}, response.read(), response.getheader("X-Hub-Head"), response.getheader("Location")
    finally:
        connection.close()


def loose(raw):
    """沒有規定順序的清單先排序，其餘原樣比較。"""
    try:
        body = json.loads(raw)
    except ValueError:
        return raw.decode(errors="replace")
    if isinstance(body, dict) and "linked_documents" in body:
        body["linked_documents"].sort()
        body["image_sizes"] = dict(sorted(body["image_sizes"].items()))
    return json.dumps(body, ensure_ascii=False)


def differs(case):
    method, path, headers = case
    mine, theirs = ask(MINE, *case), ask(THEIRS, *case)
    if mine[0] != theirs[0]:
        return f"狀態碼 {mine[0]}，應為 {theirs[0]}"
    if (theirs[1]["content-type"] or "").startswith("application/json") and mine[2] != theirs[2]:
        a, b = loose(mine[2]), loose(theirs[2])
        if a != b:
            at = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
            return f"內容在第 {at} 字開始不同\n    Rust   …{a[max(0, at - 40):at + 60]}\n    Django …{b[max(0, at - 40):at + 60]}"
    # Allow 裡的順序沒有意義；Django 會多列 OPTIONS。
    for side in (mine, theirs):
        side[1]["allow"] = ",".join(sorted({m.strip() for m in (side[1]["allow"] or "").split(",")} - {"", "HEAD", "OPTIONS"})) if side[0] == 405 else None
    if theirs[3] and mine[3] != theirs[3]:
        return f"X-Hub-Head 不同\n    Rust   {mine[3]}\n    Django {theirs[3]}"
    if theirs[0] in (301, 302) and mine[4] != theirs[4]:
        return f"轉到 {mine[4]}，應為 {theirs[4]}"
    for name in HEADERS:
        # HTML 的錯誤頁外觀不同，只比 JSON 的標頭。
        if (theirs[1]["content-type"] or "").startswith("application/json") and mine[1][name] != theirs[1][name]:
            return f"標頭 {name}：{mine[1][name]}，應為 {theirs[1][name]}"
    return None


def cases():
    def fetch(path):
        return json.loads(ask(THEIRS, "GET", path, {})[2])

    nav = fetch("/api/public/nav/")
    paths = ["/api/health", "/api/site/", "/api/public/nav/", "/api/public/collections/", "/api/public/featured/", "/api/public/popular/"]
    paths += [f"{ARTICLES}{article['document_id']}/" for article in nav["articles"]]
    paths += ["/articles/", "/articles/00000000-0000-0000-0000-000000000000/"] + [f"/articles/{a['document_id']}/" for a in nav["articles"]]
    queries = [{"page": n} for n in (*range(0, fetch(ARTICLES)["pages"] + 2), "abc", "-1", "", " 2 ", "1.0")]
    queries += [{"kind": kind, "page": n} for kind in ("album", "article", "other") for n in (1, 2)]
    queries += [{"collection": node["id"]} for node in nav["collections"]]
    queries += [{"collection": value} for value in ("x", "", "00000000-0000-0000-0000-000000000000")]
    # 搜尋：每篇標題的開頭，加上符號、大小寫、多個詞和找不到的詞。
    words = {article["title"][:4].strip() for article in nav["articles"]} | {article["title"].split()[0] for article in nav["articles"]}
    words |= {"%", "_", "\\", "(", "a", "THE", "channel 0", "說明 設定", "設定 步驟 注意", "韌體", "**", "|", "```", "不存在的詞", "\0", "x" * 300}
    queries += [{"q": word} for word in sorted(words)] + [{"q": "設定", "page": 2}, {"q": "圖", "kind": "album"}]
    paths += [f"{ARTICLES}?{urllib.parse.urlencode(query)}" for query in queries]
    yield from (("GET", path, {}) for path in paths)
    missing = f"{ARTICLES}00000000-0000-0000-0000-000000000000/"
    for method, path in (("GET", missing), ("GET", f"{ARTICLES}abc/"), ("GET", "/api/nothing/"), ("POST", ARTICLES), ("DELETE", "/api/public/nav/"),
                         ("GET", missing + "view/"), ("POST", missing + "view/"), ("HEAD", ARTICLES), ("GET", ARTICLES.rstrip("/")),
                         ("GET", ARTICLES.rstrip("/") + "?page=2"), ("GET", "//evil.example"), ("GET", "/api/nothing"), ("HEAD", "/api/health"),
                         ("HEAD", "/articles/"), ("GET", "/articles"), ("GET", f"{ARTICLES}{nav['articles'][0]['document_id'].upper()}/")):
        yield method, path, {}
    yield "GET", "/api/public/nav/", {"Sec-Fetch-Site": "cross-site"}
    yield "GET", "/api/public/nav/", {"Origin": "null"}
    yield "GET", "/api/health", {"Host": "evil.example"}


everything = list(cases())
# Django 開發站只有一個 worker，同時送太多也不會比較快。
with concurrent.futures.ThreadPoolExecutor(4) as pool:
    results = list(zip(everything, pool.map(differs, everything)))
wrong = [(case, reason) for case, reason in results if reason]
for (method, path, headers), reason in wrong[:20]:
    print(f"✗ {method} {urllib.parse.unquote(path)[:110]} {headers or ''}\n    {reason}")
print(f"比對 {len(results)} 個請求，{len(results) - len(wrong)} 個相同，{len(wrong)} 個不同")
sys.exit(bool(wrong))
