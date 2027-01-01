"""用三種身分讀取每一份文件和各種列表，Django 和 Rust 的回應要逐字相同。只讀取，不改資料。執行：contract-tests/documents.sh"""
import concurrent.futures
import json
import os
import sys
import urllib.parse

from browser import Browser

DJANGO, RUST = os.environ.get("REFERENCE_URL", "http://127.0.0.1:18092"), os.environ.get("BASE_URL", "http://127.0.0.1:18091")
WORD, ZERO = "Rust-test-7391", "00000000-0000-0000-0000-000000000000"
NAMES = ["content-type", "cache-control", "content-disposition", "content-length", "content-security-policy", "x-content-type-options",
         "referrer-policy", "cross-origin-resource-policy", "vary", "location", "accept-ranges", "etag", "content-range"]


def signed_in(name):
    visitor = Browser(DJANGO, "192.0.2.77")
    visitor.get("/accounts/login/")
    answer = visitor.form("/accounts/login/", login=f"{name}@example.com", password=WORD)
    assert answer.status == 302, (name, answer.status)
    return visitor.cookies


def ask(base, cookies, method, path):
    visitor = Browser(base)
    visitor.cookies = dict(cookies)
    headers = {"X-CSRFToken": cookies.get("csrftoken", "")}
    return visitor.ask(method, path, headers=headers)


def loose(answer):
    if not (answer.headers.get("content-type") or "").startswith("application/json") or not answer.raw:
        return "" if answer.status == 404 else answer.raw.decode(errors="replace")
    body = json.loads(answer.raw)
    if isinstance(body, dict) and "linked_documents" in body:
        body["linked_documents"].sort()
        body["image_sizes"] = dict(sorted(body["image_sizes"].items()))
    return json.dumps(body, ensure_ascii=False)


def differs(case):
    cookies, method, path = case[1:]
    mine, theirs = ask(RUST, cookies, method, path), ask(DJANGO, cookies, method, path)
    if mine.status != theirs.status:
        return f"狀態碼 {mine.status}，應為 {theirs.status}\n    Rust   {mine.text[:300]}\n    Django {theirs.text[:300]}"
    a, b = loose(mine), loose(theirs)
    if a != b:
        at = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
        return f"內容在第 {at} 字開始不同\n    Rust   …{a[max(0, at - 120):at + 100]!r}\n    Django …{b[max(0, at - 120):at + 100]!r}"
    if theirs.status in (301, 404) and "json" not in (theirs.headers.get("content-type") or ""):
        return None
    for name in NAMES:
        # 集合的順序或沒有規定順序的清單會讓長度相同但內容不同，所以長度只比下載的檔案。
        if name == "content-length" and "octet-stream" not in (theirs.headers.get("content-type") or ""):
            continue
        one, two = mine.headers.get(name), theirs.headers.get(name)
        if name == "vary":
            one = two = None
        if one != two:
            return f"標頭 {name}：{one}，應為 {two}"
    if sorted(c.split("=")[0] for c in mine.set_cookies) != sorted(c.split("=")[0] for c in theirs.set_cookies):
        return f"cookie：{mine.set_cookies}，應為 {theirs.set_cookies}"
    return None


people = {name: signed_in(name) for name in ("rt-admin", "rt-editor", "rt-viewer")}


def fetch(path):
    return json.loads(ask(DJANGO, people["rt-admin"], "GET", path).raw)


def cases():
    documents, page = [], 1
    while rows := fetch(f"/api/documents/?page={page}")["results"]:
        documents += rows
        page += 1
    categories, tags = fetch("/api/categories/"), fetch("/api/tags/")
    trashed = [row["id"] for row in fetch("/api/trash/")["results"]]
    everything = [row["id"] for row in documents]
    # 每一份文件：管理員全部都讀，其他身分讀一部分。
    for who in people:
        for at, row in enumerate(documents):
            if who != "rt-admin" and at % 6 and row["presentation"] == "article":
                continue
            one = f"/api/documents/{row['id']}/"
            yield from ((who, "GET", path) for path in (one, one + "links/", one + "download/", f"/api/read/articles/{row['id']}/", one + "versions/"))
            if who == "rt-admin":
                yield from ((who, "GET", one + path) for path in ("activity/", "publication/", "public-views/", "markdown/"))
                for version in fetch(one + "versions/").get("results", []):
                    this = f"{one}versions/{version['id']}/"
                    yield from ((who, "GET", this + path) for path in ("", "download/", "reading/"))
    # 真的規格書有幾千頁：片段、頁碼和完整的頁數列表。
    for row in [row for row in documents if row["format"] == "pdf"]:
        for word in ("reset", "clock reset", "power on reset", "register bit", "read_only", "a", "%", "0", "x y z", "不存在的詞"):
            query = urllib.parse.urlencode({"q": word})
            yield "rt-viewer", "GET", f"/api/documents/?{query}&file_format=pdf"
            yield from (("rt-viewer", "GET", f"/api/documents/{row['id']}/pages/?{query}&page={page}") for page in (1, 2, 50, 9999))
    lists = [{"page": n} for n in (1, 2, 4, 99, 0, "x", "", "1_0", "1000001", "9" * 40, "9" * 1001)]
    lists += [{"ordering": o} for o in ("updated_at", "title", "-title", "relevance", "bad", "")]
    lists += [{"category": c["id"]} for c in categories] + [{"category": c["id"], "category_scope": "direct"} for c in categories[:4]]
    lists += [{"category": c} for c in ("uncategorized", "x", ZERO)] + [{"category": ZERO, "category_scope": "x"}]
    lists += [{"tag": t["id"]} for t in tags] + [{"tag": "x"}, {"file_format": "html"}, {"file_format": "md"}, {"file_format": "pdf"}, {"file_format": "x"}]
    lists += [{"kind": k} for k in ("md", "html", "pdf", "gallery", "mistakes", "links", "article", "x")] + [{"kind": "gallery", "file_format": "html"}, {"kind": "md", "visibility": "public", "q": "a"}]
    lists += [{"visibility": v} for v in ("public", "private", "lagging", "x")] + [{"favorite": "1"}, {"favorite": "0"}]
    words = {row["title"][:3].strip() for row in documents[::3]} | {row["title"].split()[0] for row in documents[::4]} | {c["name"] for c in categories[:5]}
    words |= {t["name"] for t in tags[:5]} | {"%", "_", "\\", "(", "a", "THE", "channel 0", "設定 步驟", "**", "```", "不存在的詞", "\0", " ", "x" * 241, "'", "a & b", "!"}
    lists += [{"q": word} for word in sorted(words)] + [{"q": "設定", "ordering": o} for o in ("title", "-updated_at")] + [{"q": "設定", "page": 2}]
    for who in people:
        some = lists if who == "rt-admin" else lists[::7]
        yield from ((who, "GET", f"/api/documents/?{urllib.parse.urlencode(query)}") for query in some)
        reading = [{"q": word} for word in sorted(words)][:: 1 if who == "rt-admin" else 9]
        reading += [{"page": n} for n in (1, 3, 99, "x")] + [{"kind": k} for k in ("album", "article", "x")] + [{"collection": c["id"]} for c in categories[:6]]
        reading += [{"collection": "x"}]
        yield from ((who, "GET", f"/api/read/articles/?{urllib.parse.urlencode(query)}") for query in reading)
        for path in ("/api/read/nav/", "/api/categories/", "/api/tags/", "/api/trash/", "/api/trash/?page=2", "/api/trash/?page=x", "/api/me/recent/", "/api/me/recent/?limit=51",
                     "/api/me/recent/?limit=3", "/api/activity/", "/api/activity/?page=3", "/api/activity/?page=10001", "/api/activity/?scope=mine", "/api/activity/?scope=publish",
                     "/api/activity/?scope=x", "/api/admin/public-overview/", "/api/admin/public-overview/?days=7", "/api/admin/public-overview/?days=8", "/api/admin/featured/",
                     f"/api/categories/{categories[0]['id']}/", f"/api/categories/{categories[0]['id'].upper()}/", "/api/categories/x/", "/api/categories/a.b/", f"/api/categories/{ZERO}/",
                     f"/api/tags/{tags[0]['id']}/", f"/api/tags/{ZERO}/", "/api/tags/merge/", "/api/documents/new/", "/api/documents/bulk/", "/api/documents/resolve/", "/api/documents/resolve/?ids=x",
                     f"/api/documents/resolve/?ids={','.join([*everything[:30], *trashed, ZERO])}", f"/api/documents/incoming-links/?ids={','.join(everything[:60])}",
                     f"/api/documents/incoming-links/?ids={everything[0]},{everything[0].upper()}", "/api/documents/incoming-links/", f"/api/documents/resolve/?ids={','.join('1' * 201)}",
                     f"/api/documents/{ZERO}/", f"/api/documents/{ZERO}/links/", f"/api/documents/{ZERO}/versions/", f"/api/documents/{ZERO}/versions/{ZERO}/", f"/api/documents/{ZERO}/download/",
                     f"/api/documents/{ZERO}/activity/", f"/api/documents/{ZERO}/publication/", f"/api/documents/{ZERO}/public-views/", f"/api/read/articles/{ZERO}/", "/api/documents/x/",
                     f"/api/documents/{everything[0]}/versions/{ZERO}/", f"/api/documents/{everything[0]}/versions/?page=x", f"/api/documents/{everything[0]}/versions/?page=9",
                     f"/api/documents/{everything[0]}/download/?version={ZERO}", f"/api/documents/{everything[0]}/versions/{ZERO}/download/", f"/api/documents/{everything[0]}/favorite/",
                     f"/api/documents/{everything[0]}", "/api/tags", *(f"/api/documents/{pk}/" for pk in trashed[:2]), *(f"/api/read/articles/{pk}/" for pk in trashed[:2])):
            yield who, "GET", path
        for method, path in (("PUT", "/api/tags/"), ("HEAD", "/api/tags/"), ("HEAD", "/api/documents/"), ("PATCH", "/api/documents/"), ("PUT", f"/api/categories/{ZERO}/"),
                             ("DELETE", f"/api/documents/{ZERO}/"), ("PUT", f"/api/documents/{ZERO}/favorite/"), ("POST", f"/api/documents/{ZERO}/view/"), ("DELETE", f"/api/documents/{ZERO}/publication/"),
                             ("DELETE", f"/api/tags/{ZERO}/"), ("DELETE", "/api/categories/x/"), ("POST", f"/api/trash/{ZERO}/restore/"), ("DELETE", "/api/trash/")):
            yield who, method, path
    for path in ("/api/documents/", "/api/tags/", "/api/trash/", "/api/read/nav/", "/api/admin/featured/", "/api/documents/resolve/", f"/api/documents/{ZERO}/links/"):
        yield "訪客", "GET", path


people["訪客"] = {}
listed = []
seen_cases = set()
visitor = people.pop("訪客")
for who, method, path in cases():
    if (who, method, path) not in seen_cases:
        seen_cases.add((who, method, path))
        listed.append((who, people.get(who, visitor), method, path))
with concurrent.futures.ThreadPoolExecutor(4) as pool:
    results = list(zip(listed, pool.map(differs, listed)))
wrong = [(case, reason) for case, reason in results if reason]
for (who, _, method, path), reason in wrong[: int(os.environ.get("SHOW", 25))]:
    print(f"✗ {who} {method} {urllib.parse.unquote(path)[:150]}\n    {reason}")
print(f"讀取：比對 {len(results)} 個請求，{len(results) - len(wrong)} 個相同，{len(wrong)} 個不同")
sys.exit(bool(wrong))
