"""文件、版本、集合、標籤、回收桶和發布的操作。執行：contract-tests/documents.sh"""
import json
import pathlib
import sys
import urllib.parse

from pair import ZERO, both, Side, sql

# 測試用的小 PDF 由 km 的程式產生。
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "km/backend/documents"))
from pdf_samples import sample  # noqa: E402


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


def pdf(side):
    """PDF：權限、壞掉的檔案、版本、分段下載、搜尋的頁碼、不能公開。"""
    d = "/api/documents/"
    words = ["Alpha manual start", "", "REG A LOCK watchdog", "第四頁 看門狗", "Entry . . . . . . . . . . . . . . . . . . . . . . . . . . . watchdog reset", "watchdog far " + "x " * 60 + "reset",
             "the watchdog reset (a.c) " + "tail " * 40] + [f"Chapter {n} valve" for n in range(8, 53)]
    book, scan = sample(words), sample(["", ""])
    for who in ("rt-editor", "rt-viewer", "rt-admin"):
        side.who = who
        side.send(d, "手冊 1.PDF", book, title="PDF 手冊")
    side.send(d, "again.pdf", book)
    for name, content in (("empty.pdf", b""), ("text.pdf", b"not a pdf"), ("cut.pdf", b"%PDF-1.4\nbroken"), ("locked.pdf", sample(["secret"], password="x")), ("late.pdf", b" " * 1100 + book), ("book.html", book)):
        side.send(d, name, content)
    side.send(d, "junk.pdf", b"junk\n" + sample(["junk before"]))
    side.send(d, "nocopy.pdf", sample(["do not copy"], no_copying=True))
    blank = side.send(d, "scan.pdf", scan)["id"]
    one = json.loads(side.people[side.who].ask("GET", d + "?q=PDF+%E6%89%8B%E5%86%8A").raw)["results"][0]
    at, first = f"{d}{one['id']}/", one["current_version"]["id"]
    side.do("GET", at)
    side.do("GET", f"{d}{blank}/")
    for name, content in (("b.md", b"# no"), ("b.pdf", book), ("b.pdf", sample(["second watchdog"]))):
        side.send(at + "versions/", name, content)
    second = side.do("GET", at)["current_version"]["id"]
    side.send(at + "markdown/", "b.pdf", sample(["edit"]), base_version=second)
    side.do("POST", f"{at}versions/{first}/restore/", {"base_version": second, "note": "回到第一版"})
    side.do("GET", at + "versions/")
    for version in (first, second):
        for path in ("", "reading/", "preview/"):
            side.do("GET", f"{at}versions/{version}/{path}")
    size = len(book)
    for asked in (None, "bytes=0-99", f"bytes={size - 10}-", "bytes=-20", f"bytes=-{size * 2}", "bytes=-0", f"bytes={size}-", f"bytes=5-{size * 9}", "bytes=9-5", "bytes=0-1,5-6", "bytes=x-", "bytes=-", "items=0-5",
                  "bytes=" + "1" * 19 + "-", " bytes=3-4 "):
        for held in (None, "right", '"wrong"'):
            for path in (f"{at}versions/{first}/download/", at + "download/"):
                headers = {} if asked is None else {"Range": asked}
                if held:
                    headers["If-Range"] = side.people[side.who].ask("GET", path).headers["ETag"] if held == "right" else held
                answer = side.people[side.who].ask("GET", path, headers=headers)
                named = {name: answer.headers.get(name) for name in ("Content-Type", "Content-Length", "Content-Range", "Content-Disposition", "Accept-Ranges", "ETag", "Cache-Control",
                                                                     "Content-Security-Policy", "X-Content-Type-Options")}
                side.steps.append((f"分段 {asked} {held} {path[-20:]}", side.plain(f"{answer.status} {named} {answer.raw.hex()}")))
    for who in ("rt-admin", "rt-viewer"):
        side.who = who
        for q in ("watchdog", "watchdog reset", "reset watchdog", "reg_a_lock", "REG_A__LOCK", "_", "valve", "chapter valve", "看門狗", "看門狗 watchdog", "a.c", "手冊", "手冊 watchdog", "手冊 沒有", "沒有", "", " ", "x" * 241, "%"):
            query = urllib.parse.quote(q)
            side.do("GET", f"{d}?q={query}&file_format=pdf")
            side.do("GET", f"/api/read/articles/?q={query}")
            for page in ("", "&page=2", "&page=3", "&page=0", "&page=x"):
                side.do("GET", f"{at}pages/?q={query}{page}")
        side.do("GET", f"{d}{blank}/pages/?q=a")
        side.do("GET", f"{d}{ZERO}/pages/?q=a")
        side.do("GET", at + "pages/")
        side.do("POST", at + "pages/?q=a")
        side.do("GET", f"/api/read/articles/{one['id']}/")
        side.do("GET", f"/api/read/articles/{blank}/")
    side.who = "rt-admin"
    now = side.do("GET", at)["current_version"]["id"]
    side.do("PUT", at + "publication/", {"version": now, "title": "PDF 手冊"})
    side.do("PUT", at + "publication/", {"version": now, "title": "x"})
    side.do("POST", at + "preview/")
    side.do("PATCH", at, {"title": "換了名字"})
    for most in (1, 101, None):
        # 只比上限：資料庫實際占用的大小兩邊不一定相同。
        answer = side.people[side.who].json("PUT", "/api/admin/storage/", json.dumps({"file_limits": {"pdf": most}}))
        side.steps.append((f"PDF 上限 {most}", f"{answer.status} {json.loads(answer.raw)['file_limits']}"))
        side.send(d, "big.pdf", book + b"%" * (1 << 20))
    # 以前沒有存下文字的版本，由維護作業補上。
    sql(side.database, f"UPDATE documents_version SET search_text = NULL WHERE document_id = '{one['id']}'")
    side.do("GET", at)
    side.do("POST", f"{at}versions/{second}/restore/", {"base_version": now})
    sql(side.database, f"UPDATE documents_version SET search_text = NULL WHERE document_id = '{one['id']}'")
    side.do("POST", "/api/admin/system/maintenance/")
    side.do("GET", f"{at}pages/?q=watchdog")
    side.do("DELETE", at)
    side.do("GET", at + "pages/?q=a")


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


def kinds(side):
    """每種文件的數量和篩選：現在的資料，以及改成相簿、公開、移到回收桶之後。"""
    def look():
        for who in ("rt-admin", "rt-viewer"):
            side.who = who
            for kind in ("md", "html", "pdf", "gallery", "mistakes", "links"):
                side.do("GET", f"/api/documents/?kind={kind}")
        side.who = "rt-admin"
        # 只比內容的數量：資料庫和磁碟的大小兩邊不一定相同。
        answer = side.people[side.who].ask("GET", "/api/admin/system/")
        side.steps.append(("內容統計", f"{answer.status} {json.dumps(json.loads(answer.raw)['content'], sort_keys=True)}"))

    look()
    rows = sql(side.database, "SELECT d.id, d.current_version_id FROM documents_document d WHERE d.format = 'md' AND d.presentation = 'article' AND NOT d.is_trashed"
                              " AND NOT EXISTS (SELECT 1 FROM documents_articlepublication p WHERE p.document_id = d.id)"
                              " AND NOT EXISTS (SELECT 1 FROM clipper_clippedarticle c WHERE c.document_id = d.id) ORDER BY d.created_at, d.id LIMIT 2").splitlines()
    for row in rows:
        document, version = row.split("|")
        side.do("PATCH", f"/api/documents/{document}/", {"presentation": "gallery"})
        title = sql(side.database, f"SELECT title FROM documents_document WHERE id = '{document}'").strip()
        side.do("POST", f"/api/documents/{document}/publication/", {"version": version, "title": title})
    look()
    pictured = sql(side.database, "SELECT DISTINCT document_id FROM documents_documentimage ORDER BY document_id LIMIT 3").splitlines()
    for document in pictured + [rows[0].split("|")[0]]:
        side.do("DELETE", f"/api/documents/{document}/")
    look()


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


sys.exit(bool(both(Side, errors, daily, pdf, covers, kinds, forget)[2]))
