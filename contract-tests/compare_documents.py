"""在兩份相同的資料上做同一套操作，再比對每一步的回應、整個資料庫和所有檔案。執行：contract-tests/documents.sh"""
import concurrent.futures
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys

from browser import Browser

HERE = pathlib.Path(__file__).resolve().parent
RUST, DJANGO = "http://127.0.0.1:18095", "http://127.0.0.1:18096"
SIDES = {DJANGO: ("django", "km_library_django"), RUST: ("rust", "km_library_rust")}
FILES = pathlib.Path(os.environ["FILES"])
ZERO, WORD = "00000000-0000-0000-0000-000000000000", "Rust-test-7391"
UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
# 之後的階段才會做的部分：Telegram 通知。
LATER = {"messaging_outbox", "messaging_messengerstate", "django_session", "hub_security_cache"}


def sql(database, query):
    command = ["docker", "compose", "exec", "-T", "db", "psql", "-U", "hub", "-d", database, "-v", "ON_ERROR_STOP=1", "-Atc", query]
    return subprocess.run(command, cwd=HERE.parent, capture_output=True, text=True, check=True).stdout


class Side:
    """一邊的操作。原本就有的 id 不變；新的 id 依出現順序編號。"""

    def __init__(self, base):
        self.base, (self.folder, self.database) = base, SIDES[base]
        self.steps, self.names = [], {}
        self.old = set(re.findall(UUID.pattern + r"|\b[0-9a-f]{64}\b", subprocess.run(["docker", "compose", "exec", "-T", "db", "pg_dump", "-U", "hub", "-d", self.database, "--data-only"],
                                                   cwd=HERE.parent, capture_output=True, text=True, check=True).stdout))
        self.people = {name: self.sign_in(name) for name in ("rt-admin", "rt-editor", "rt-viewer")}
        self.who = "rt-editor"

    def sign_in(self, name):
        browser = Browser(self.base, "192.0.2.9")
        browser.get("/accounts/login/")
        assert browser.form("/accounts/login/", login=f"{name}@example.com", password=WORD).status == 302, name
        return browser

    def plain(self, text):
        text = UUID.sub(lambda m: m[0] if m[0] in self.old or m[0] == ZERO else self.names.setdefault(m[0], f"NEW-{len(self.names)}"), text)
        # 搜尋片段可能從 id 的中間開始；自動編號在交易取消後會跳號。
        text = re.sub(r'"id": \d+', '"id": N', re.sub(r"…[0-9a-f-]{1,35}/", "…/", text))
        # 內容裡有新的 id 時雜湊值會不同，所以新的雜湊值也依出現順序編號；檔案的內容在 stored 裡比。
        text = re.sub(r"\b[0-9a-f]{64}\b", lambda m: m[0] if m[0] in self.old else self.names.setdefault(m[0], f"NEW-{len(self.names)}"), text)
        return re.sub(r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d(:\d\d)?)", "TIME", text)

    def note(self, name, answer):
        kind = (answer.headers.get("Content-Type") or "").split(";")[0]
        text = answer.text
        if kind == "application/json" and answer.raw:
            body = json.loads(answer.raw)
            if isinstance(body, dict) and "linked_documents" in body:
                body["linked_documents"].sort(key=self.plain)
            text = json.dumps(body, ensure_ascii=False)
        elif answer.status >= 400:
            text = "ERROR PAGE" if text else ""
        self.steps.append((f"{self.who} {name}", f"{answer.status} {kind if text else ''} {self.plain(text)}"))
        try:
            return json.loads(answer.raw)
        except ValueError:
            return {}

    def do(self, method, path, body=None):
        raw = body if isinstance(body, str) else "" if body is None else json.dumps(body, ensure_ascii=False)
        return self.note(f"{method} {self.plain(path)[:90]} {self.plain(raw)[:120]!r}", self.people[self.who].json(method, path, raw))

    def send(self, path, name=None, content=b"", kind="application/octet-stream", **fields):
        """multipart 表單。"""
        browser, line = self.people[self.who], "----km-boundary"
        parts = [f'--{line}\r\nContent-Disposition: form-data; name="{key}"\r\n\r\n{one}\r\n'.encode()
                 for key, value in fields.items() for one in (value if isinstance(value, list) else [value])]
        if name is not None:
            parts.append(f'--{line}\r\nContent-Disposition: form-data; name="file"; filename="{name}"\r\nContent-Type: {kind}\r\n\r\n'.encode() + content + b"\r\n")
        answer = browser.ask("POST", path, b"".join(parts) + f"--{line}--\r\n".encode(),
                             {"Content-Type": f"multipart/form-data; boundary={line}", "X-CSRFToken": browser.cookies["csrftoken"]})
        return self.note(f"上傳 {self.plain(path)[:80]} {name!r} {self.plain(str(fields))[:100]}", answer)

    def tables(self):
        """每個表的內容，新的 id 和時間換成固定的字；自動編號的 id 不比。"""
        found = {}
        for table in sql(self.database, "SELECT tablename FROM pg_tables WHERE schemaname = 'public' ORDER BY 1").split():
            if table not in LATER:
                rows = [json.loads(line) for line in sql(self.database, f"SELECT row_to_json(t) FROM {table} t").splitlines()]
                for row in rows:
                    if isinstance(row.get("id"), int):
                        row.pop("id")
                    for key in ("last_login", "session_version", "password"):
                        row.pop(key, None)
                found[table] = sorted(self.plain(json.dumps(row, ensure_ascii=False)) for row in rows)
        return found

    def stored(self):
        root = FILES / self.folder / "documents"
        found, sums = [], dict(row.split("|") for row in sql(self.database, "SELECT path, sha256 FROM documents_version").splitlines())
        for path in root.rglob("*"):
            name = self.plain(str(path.relative_to(root)))
            if name.startswith("."):
                name = re.sub(r"[^/]+$", "*", name)
            what = "folder"
            if path.is_file():
                raw, real = path.read_bytes(), str(path.relative_to(root))
                what = hashlib.sha256(self.plain(raw.decode("latin-1")).encode()).hexdigest()[:12]
                if real in sums:
                    what += " 雜湊值" + ("正確" if sums.pop(real) == hashlib.sha256(raw).hexdigest() else "錯誤")
            found.append(f"{name} {oct(path.stat().st_mode & 0o777)} {what}")
        found += [f"檔案不見了 {self.plain(path)}" for path in sums]
        return sorted(found)


def errors(side):
    """填錯的內容。"""
    d = "/api/documents/"
    one = side.send(d, "錯誤 測試.md", "# 錯誤測試\n".encode())["id"]
    at = f"{d}{one}/"
    for body in ("", "{", "[]", "null", '"x"', "{}", '{"title":null}', '{"title":""}', '{"title":"  "}', '{"title":"\\u0000"}', '{"title":[]}', '{"title":5}', '{"title":true}',
                 json.dumps({"title": "x" * 241}), '{"category":"x"}', f'{{"category":"{ZERO}"}}', '{"category":5}', '{"category":""}', '{"category":true}', '{"tags":"x"}', '{"tags":["x"]}',
                 f'{{"tags":["{ZERO}"]}}', '{"tags":[5]}', '{"tags":null}', '{"tags":{}}', '{"presentation":"x"}', '{"presentation":""}', '{"presentation":null}', '{"presentation":"mistakes"}',
                 '{"presentation":"links"}', '{"gallery_layout":"x"}', '{"gallery_layout":""}', '{"gallery_layout":null}', '{"cover_image":"x"}', f'{{"cover_image":"{ZERO}"}}', '{"cover_image":null}',
                 '{"cover_crop":{"x":0,"y":0,"width":10}}', '{"cover_crop":{}}', '{"cover_crop":5}', '{"cover_crop":{"x":-1,"y":"a","width":0}}', '{"cover_crop":null}',
                 '{"title":"\\ud800"}', '{"title":"x","title":"y"}', '{"category":"x","tags":["x"],"title":""}'):
        side.do("PATCH", at, body)
    for path in (at + "versions/", d):
        side.send(path)
        side.send(path, "", b"x")
        side.send(path, "a.txt", b"x")
        side.send(path, "a.MD", b"")
        side.send(path, "a.md", b"\xff\xfe")
        side.send(path, "a.md", b"a\0b")
        side.send(path, "noext", b"x")
        side.send(path, ".md", b"only a dot")
        side.send(path, "a.html", b"<p>x</p>")
        side.send(path, "a.md", b"note", note="x" * 501)
        side.send(path, "a.md", b"note", force="maybe")
        side.send(path, "a.md", b"note", note="a\0b")
        side.do("POST", path, {"file": "x"})
        side.do("POST", path, "")
    side.send(d, "b.md", b"title", title="x" * 241, tags=["x", ZERO], category="x")
    for body in ("{}", '{"title":""}', '{"title":"a","category":"x"}', '{"title":"/","presentation":"links"}', '{"title":"\u3000"}'):
        side.do("POST", d + "new/", body)
    for fields in ({}, {"base_version": "x"}, {"base_version": ZERO}):
        side.send(at + "markdown/", "a.md", b"edit", **fields)
    side.do("GET", at + "markdown/")
    for body in ("{}", '{"base_version":"x"}', f'{{"base_version":"{ZERO}"}}', f'{{"base_version":"{ZERO}","note":"{"x" * 501}"}}'):
        side.do("POST", f"{at}versions/{ZERO}/restore/", body)
    first = side.do("GET", at)["current_version"]["id"]
    side.do("POST", f"{at}versions/{first}/restore/", {"base_version": first})
    side.do("POST", f"{at}versions/{first}/restore/", {"base_version": ZERO})
    for body in ("{}", '{"ids":[]}', '{"ids":"x"}', '{"ids":["x"],"action":"x"}', json.dumps({"ids": [ZERO] * 101, "action": "trash"}), json.dumps({"ids": [one, ZERO], "action": "trash"}),
                 *(json.dumps({"ids": [one], "action": a}) for a in ("move", "add_tags", "remove_tags", "organize", "withdraw", "x")), json.dumps({"ids": [one], "action": "move", "category": "x"}),
                 json.dumps({"ids": [one], "action": "add_tags", "tags": [ZERO]}), json.dumps({"ids": [one], "action": "move", "category": None})):
        side.do("POST", d + "bulk/", body)
    for path, bodies in {"/api/categories/": ("{}", '{"name":""}', '{"name":null}', json.dumps({"name": "x" * 121}), '{"name":"a","color":"pink"}', '{"name":"a","color":null}', '{"name":"a","parent":"x"}',
                                              f'{{"name":"a","parent":"{ZERO}"}}', json.dumps({"name": "a", "description": "x" * 1001}), '{"name":"a","description":null}', "[]"),
                         "/api/tags/": ("{}", '{"name":""}', '{"name":" "}', '{"name":null}', json.dumps({"name": "x" * 61}), '{"name":{}}')}.items():
        for body in bodies:
            side.do("POST", path, body)
    side.who = "rt-admin"
    for body in ("{}", '{"version":"x","title":""}', f'{{"version":"{ZERO}","title":"x"}}', f'{{"version":"{ZERO}","title":"錯誤 測試"}}', f'{{"version":"{first}","title":"錯誤 測試 "}}'):
        side.do("POST", at + "publication/", body)
    for body in ("{}", '{"html_mode":"x"}', '{"html_mode":"interactive"}', '{"html_mode":null}'):
        side.do("PUT", at + "html-mode/", body)
    for body in ("{}", '{"documents":null}', '{"documents":"x"}', '{"documents":["x"]}', json.dumps({"documents": [ZERO] * 7}), json.dumps({"documents": [one, one]}), json.dumps({"documents": [one]})):
        side.do("PUT", "/api/admin/featured/", body)
    for body in ("{}", '{"number":"x"}', '{"number":0}', '{"number":5}', '{"number":1}', '{"number":1.5}', '{"number":"1","reason":null}', json.dumps({"number": 1, "reason": "x" * 201})):
        side.do("POST", f"{at}versions/{first}/delete/", body)
        side.do("POST", f"{at}versions/{ZERO}/delete/", body)
    for body in ("{}", '{"sources":[],"target":"x"}', '{"sources":["x"]}', json.dumps({"sources": [ZERO], "target": ZERO}), json.dumps({"sources": [ZERO], "target": first}), json.dumps({"sources": [ZERO] * 51, "target": first})):
        side.do("POST", "/api/tags/merge/", body)
    side.do("DELETE", at)
    for body in ("{}", '{"title":"x"}', '{"confirm":true,"title":"x"}', '{"confirm":false,"title":"錯誤 測試"}', '{"confirm":"x","title":""}', '{"confirm":null,"title":null}'):
        side.do("POST", f"/api/trash/{one}/delete/", body)
    side.who = "rt-viewer"
    for method, path in (("POST", d), ("POST", d + "new/"), ("POST", d + "bulk/"), ("PATCH", at), ("DELETE", at), ("POST", at + "versions/"), ("POST", at + "markdown/"), ("POST", "/api/tags/"),
                         ("POST", "/api/categories/"), ("GET", "/api/trash/"), ("POST", f"/api/trash/{one}/restore/"), ("POST", f"/api/trash/{one}/delete/"), ("POST", at + "publication/")):
        side.do(method, path, "{}")
    side.who = "rt-editor"


def daily(side):
    """平常的使用方式。"""
    d = "/api/documents/"
    parent = side.do("POST", "/api/categories/", {"name": " 測試集合 ", "description": "說明"})["id"]
    child = side.do("POST", "/api/categories/", {"name": "子集合", "parent": parent, "color": "red"})["id"]
    third = side.do("POST", "/api/categories/", {"name": "另一個", "parent": parent, "color": ""})["id"]
    top = side.do("POST", "/api/categories/", {"name": "最上層的"})["id"]
    side.do("POST", "/api/categories/", {"name": "子集合", "parent": parent})
    side.do("POST", "/api/categories/", {"name": "測試集合"})
    tags = [side.do("POST", "/api/tags/", {"name": f"測試標籤 {n}"})["id"] for n in range(4)]
    side.do("POST", "/api/tags/", {"name": "測試標籤 1"})
    side.do("PATCH", f"/api/tags/{tags[0]}/", {"name": "測試標籤 1"})
    side.do("PATCH", f"/api/tags/{tags[0]}/", {"name": "改過的標籤"})
    side.do("PATCH", f"/api/tags/{tags[0]}/", {})

    hello = "# 你好\n\n設定步驟 **重要**\r\n```\n/read/x\n```\n".encode()
    a = side.send(d, "你好 世界.md", hello, note=" 第一版 ", category=child, tags=tags[:2])
    side.send(d, "copy.md", hello)
    b = side.send(d, "copy.md", hello, force="true", title=" 另存 ")
    side.send(d, "../x\\路徑.md", b"\xef\xbb\xbfpath")
    side.send(d, "長" * 250 + ".md", b"long name")
    side.send(d, "quote\\\"d;.md", b"quote")
    new = side.do("POST", d + "new/", {"title": " 新 / 的:文件. ", "category": parent, "tags": [tags[2], tags[2]], "presentation": "gallery"})
    at, other = f"{d}{a['id']}/", b["id"]
    v1 = a["current_version"]["id"]
    links = f"[a](/app/docs/{other}/) http://localhost:18080/read/{new['id']}/ https://x.test/articles/{ZERO}/ `/read/{ZERO}/` /read/{a['id']}/ /articles/{ZERO}".encode()
    v2 = side.send(at + "versions/", "new name.md", links, note="第二版")["current_version"]["id"]
    side.send(at + "versions/", "same.md", links)
    side.send(at + "versions/", "same.md", links, force="1")
    side.send(at + "markdown/", "ignored.md", b"old draft", base_version=v2)
    now = side.do("GET", at)["current_version"]["id"]
    v4 = side.send(at + "markdown/", "ignored.md", links + b"\n\nedited", base_version=now, note="編輯")["current_version"]["id"]
    v5 = side.do("POST", f"{at}versions/{v1}/restore/", {"base_version": v4, "note": "回到第一版"})["current_version"]["id"]
    v6 = side.send(at + "markdown/", "x.md", links + b"\r\nlast", base_version=v5)["current_version"]["id"]
    for path in ("", "links/", "versions/", "versions/?page=2", "activity/", f"versions/{v5}/", f"versions/{v1}/download/", "download/", f"download/?version={v1}", f"download/?version={v6}", f"versions/{v1}/reading/"):
        side.do("GET", at + path)
    side.do("GET", f"{d}{other}/links/")
    side.do("GET", f"{d}incoming-links/?ids={other},{a['id']},{new['id']}")
    side.do("GET", f"{d}resolve/?ids={other},{new['id']},{ZERO}")
    side.do("GET", f"/api/read/articles/{a['id']}/")

    for body in ({"title": "改名"}, {"title": "改名"}, {"category": top, "tags": [tags[3], tags[1]]}, {"tags": []}, {"category": None}, {"presentation": "gallery", "gallery_layout": "grid"},
                 {"presentation": "article"}, {}, {"title": "全部", "category": child, "tags": tags}):
        side.do("PATCH", at, body)
    for body in ({"parent": top}, {"parent": child}, {"parent": parent}, {"name": "最上層的"}, {"name": "改名集合", "description": "", "color": "gray"}, {"parent": None}, {}):
        side.do("PATCH", f"/api/categories/{parent}/", body)
    side.do("PATCH", f"/api/categories/{third}/", {"name": "子集合"})
    side.do("PATCH", f"/api/categories/{third}/", {"parent": None})
    for body in ({}, {"parent": parent, "before": child}, {"parent": parent, "before": None}, {"parent": None, "before": child}, {"parent": None, "before": top}, {"parent": third, "before": None}, {"parent": "x", "before": "x"}):
        side.do("POST", f"/api/categories/{third}/move/", body)
    side.do("POST", f"/api/categories/{ZERO}/move/", {"parent": None, "before": None})
    side.do("DELETE", f"/api/categories/{parent}/")
    side.do("DELETE", f"/api/categories/{child}/")
    side.do("DELETE", f"/api/categories/{third}/")

    ids = [a["id"], other, new["id"]]
    for body in ({"action": "move", "category": top}, {"action": "add_tags", "tags": tags[:2]}, {"action": "remove_tags", "tags": tags[1:3]}, {"action": "organize", "category": top, "tags": tags[1:3]},
                 {"action": "organize", "tags": tags[1:3]}):
        side.do("POST", d + "bulk/", {"ids": [*ids, ids[0]], **body})
    for pk in ids:
        side.do("PUT", f"{d}{pk}/favorite/")
        side.do("PUT", f"{d}{pk}/favorite/")
        side.do("POST", f"{d}{pk}/view/")
    side.do("POST", f"{d}{ids[0]}/view/")
    side.do("DELETE", f"{d}{other}/favorite/")
    for path in ("/api/me/recent/", "/api/documents/?favorite=true", "/api/activity/", "/api/activity/?scope=mine&page=2", "/api/documents/?q=edited", "/api/documents/?q=%E8%A8%AD%E5%AE%9A&ordering=title",
                 "/api/categories/", "/api/tags/", "/api/read/nav/", "/api/read/articles/?q=last"):
        side.do("GET", path)

    # ---- 管理員：HTML、發布、精選、刪除版本
    side.who = "rt-admin"
    page = b"<!DOCTYPE html><title>T</title><style>p{color:red;position:fixed}</style><script>alert(1)</script><p onclick=x style='color:blue;background:url(x)'>Hello &amp; <b>world</b><a href=javascript:x>x</a>"
    h = side.send(d, "page.HTML", page)
    ht = f"{d}{h['id']}/"
    side.send(at + "versions/", "page.html", b"<p>wrong kind")
    side.send(ht + "versions/", "page.md", b"wrong kind")
    side.send(ht + "markdown/", "page.html", b"<p>edit", base_version=h["current_version"]["id"])
    for mode in ("interactive", "interactive", "static"):
        side.do("PUT", ht + "html-mode/", {"html_mode": mode})
    side.do("GET", f"{ht}versions/{h['current_version']['id']}/reading/")
    side.do("GET", f"/api/read/articles/{h['id']}/")
    side.do("PATCH", ht, {"presentation": "gallery"})
    side.do("POST", ht + "publication/", {"version": h["current_version"]["id"], "title": "page"})
    title = side.do("GET", at)["title"]
    for version in (v2, v6, v2):
        side.do("POST", at + "publication/", {"version": version, "title": title})
    side.do("GET", at)
    side.do("PUT", "/api/admin/featured/", {"documents": [h["id"], a["id"]]})
    side.do("PUT", "/api/admin/featured/", {"documents": [a["id"], h["id"], other]})
    side.do("PUT", "/api/admin/featured/", {"documents": [a["id"]]})
    side.do("PUT", "/api/admin/featured/", {"documents": [a["id"], h["id"]]})
    side.do("GET", f"/api/public/articles/{h['id']}/")
    for path in ("/api/admin/public-overview/", "/api/documents/?visibility=lagging", at + "public-views/", "/api/activity/?scope=publish"):
        side.do("GET", path)
    for version, number in ((v6, 6), (v2, 2), (v5, 4), (v5, 5), (v1, 1), (v1, 1)):
        side.do("POST", f"{at}versions/{version}/delete/", {"number": number, "reason": " 不要了 "})
    side.do("GET", at + "versions/")
    side.do("DELETE", ht + "publication/")
    side.do("DELETE", ht + "publication/")
    side.do("POST", d + "bulk/", {"ids": ids, "action": "withdraw"})
    side.do("POST", at + "publication/", {"version": v6, "title": title})
    side.do("POST", "/api/tags/merge/", {"sources": [tags[0], tags[1], tags[0]], "target": tags[3]})
    side.do("DELETE", f"/api/tags/{tags[2]}/")
    side.do("GET", at + "activity/")
    side.do("DELETE", at)
    side.do("POST", d + "bulk/", {"ids": [other, new["id"]], "action": "trash"})
    side.do("GET", "/api/trash/")
    side.do("GET", at)
    side.do("DELETE", f"/api/categories/{top}/")
    side.do("GET", f"{d}resolve/?ids={other},{a['id']}")
    side.do("POST", f"/api/trash/{a['id']}/restore/")
    side.do("POST", f"/api/trash/{a['id']}/restore/")
    side.do("POST", f"/api/trash/{other}/delete/", {"title": "另存", "confirm": True})


def covers(side):
    """真實文件的封面和裁切範圍。"""
    side.who = "rt-admin"
    rows = sql(side.database, "SELECT DISTINCT ON (d.id) d.id, i.id, i.width, i.height FROM documents_document d JOIN documents_documentimage i ON i.document_id = d.id"
                              " WHERE NOT d.is_trashed ORDER BY d.id, i.id LIMIT 8").splitlines()
    for row in rows:
        document, image, width, height = row.split("|")
        at, width, height = f"/api/documents/{document}/", int(width), int(height)
        for body in ({"cover_image": image}, {"cover_crop": {"x": 0, "y": 0, "width": width}}, {"cover_crop": {"x": 0, "y": 0, "width": min(width, height)}}, {"cover_crop": {"x": 5, "y": 3, "width": min(width, height) - 9}},
                     {"cover_crop": {"x": 0, "y": 0, "width": 5}}, {"cover_crop": {"x": 2**62, "y": 0, "width": 400}}, {"title": "換標題"}, {"cover_image": image}, {"cover_crop": None},
                     {"cover_image": image, "cover_crop": {"x": 0, "y": 0, "width": min(width, height)}}):
            side.do("PATCH", at, body)
        side.do("GET", f"/api/documents/?q=換標題&page=1".replace("換標題", "%E6%8F%9B"))
    side.do("PATCH", f"/api/documents/{rows[0].split('|')[0]}/", {"cover_image": rows[1].split("|")[1]})


def forget(side):
    """把所有的文件都移到回收桶再永久刪除，確認每個相關的表都清乾淨。"""
    side.who = "rt-admin"
    rows = [row.split("|", 1) for row in sql(side.database, "SELECT id, title FROM documents_document ORDER BY created_at, id").splitlines()]
    for pk, title in rows:
        side.do("DELETE", f"/api/documents/{pk}/")
    side.do("GET", "/api/trash/")
    side.do("GET", "/api/trash/?page=2")
    for pk, title in rows[::7]:
        side.do("POST", f"/api/trash/{pk}/restore/")
        side.do("DELETE", f"/api/documents/{pk}/")
    for pk, title in rows:
        side.do("POST", f"/api/trash/{pk}/delete/", {"title": title, "confirm": True})


def compare(name, theirs, mine):
    wrong = 0
    for (what, a), (_, b) in zip(theirs, mine):
        if a != b:
            wrong += 1
            at = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
            if wrong <= int(os.environ.get("SHOW", 25)):
                print(f"✗ {name} {what}\n    Django …{a[max(0, at - 100):at + 150]!r}\n    Rust   …{b[max(0, at - 100):at + 150]!r}")
    assert len(theirs) == len(mine), (name, len(theirs), len(mine))
    return wrong


def differences(name, theirs, mine):
    extra, missing = [x for x in mine if x not in theirs], [x for x in theirs if x not in mine]
    for title, rows in (("Rust 多了", extra), ("Rust 少了", missing)):
        for row in rows[:4]:
            print(f"✗ {name} {title}：{row[:600]}")
    if not extra and not missing and len(theirs) != len(mine):
        print(f"✗ {name} 筆數 {len(mine)}，應為 {len(theirs)}")
        return 1
    return len(extra) + len(missing)


def run(base):
    side = Side(base)
    states = []
    for scenario in (errors, daily, covers, forget):
        scenario(side)
        states.append((scenario.__name__, side.tables(), side.stored()))
    return side.steps, states


with concurrent.futures.ThreadPoolExecutor(2) as pool:
    (their_steps, their_states), (my_steps, my_states) = pool.map(run, (DJANGO, RUST))
wrong = compare("", their_steps, my_steps)
rows = 0
for (name, tables, stored), (_, my_tables, my_stored) in zip(their_states, my_states):
    for table in tables:
        rows += len(tables[table])
        wrong += differences(f"{name} 之後的 {table}", tables[table], my_tables[table])
    wrong += differences(f"{name} 之後的檔案", stored, my_stored)
print(f"操作：比對 {len(their_steps)} 個步驟、{rows} 筆資料、{sum(len(s[2]) for s in their_states)} 個檔案，{wrong} 個不同")
sys.exit(bool(wrong))
