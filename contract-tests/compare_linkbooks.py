"""連結本的操作。執行：contract-tests/linkbooks.sh"""
import sys

from compare_media import Media
from pair import ZERO, both, sql

L = "/api/linkbooks/"


class Books(Media):
    def __init__(self, base):
        super().__init__(base)
        self.who = "rt-admin"

    def ids(self, book):
        return {row["title"]: row["id"] for row in self.do("GET", f"{L}{book}/")["items"]}

    def groups(self, book):
        return self.do("GET", f"{L}{book}/")["groups"]


def reading(side):
    books = sql(side.database, "SELECT id FROM documents_document WHERE presentation = 'links' ORDER BY 1").split()
    items = sql(side.database, "SELECT id FROM linkbooks_linkitem ORDER BY 1 LIMIT 3").split()
    plain = sql(side.database, "SELECT id FROM documents_document WHERE presentation = 'article' ORDER BY 1 LIMIT 1").strip()
    for on in ("true", "false", "true"):
        side.set(f"INSERT INTO linkbooks_linksettings (id, enabled) VALUES (1, {on}) ON CONFLICT (id) DO UPDATE SET enabled = {on}")
        for who in ("rt-admin", "rt-editor", "rt-viewer"):
            side.who = who
            side.do("GET", L)
            side.do("GET", L + "shelf/")
            side.do("GET", "/api/admin/linkbooks/")
            for book in (*books, plain, ZERO, "x"):
                side.do("GET", f"{L}{book}/")
            for item in (*items, ZERO, "x"):
                side.do("GET", f"{L}items/{item}/")
            for query in ("", "?q=", "?q=a", "?q=claude", "?q=a%20e", "?q=%25", "?q=a&category=uncategorized", f"?q=a&category={ZERO}", "?q=a&category=x", "?q=%00", "?q=" + "x" * 241):
                side.do("GET", f"{L}search/{query}")
            for path in ("", "items/change/", "items/remove/", "items/restore/"):
                side.do("POST", L + path, {})
            side.do("DELETE", L)
    for path in (L, L + "shelf/", "/api/admin/linkbooks/"):
        side.look(path, who="訪客")


def writing(side):
    side.who = "rt-admin"
    book = side.do("POST", L, {"title": " 我的  文件 ", "presentation": "gallery"})["id"]
    other = side.do("POST", L, {"title": "另一本"})["id"]
    side.do("POST", L, {"title": " "})
    side.do("POST", L, {"title": "x", "category": ZERO, "tags": ["x"]})
    at = f"{L}{book}/"

    def add(url, title="標題", where=at, **more):
        return side.do("POST", where + "items/", {"url": url, "title": title, **more}).get("id")
    a = add("https://a.com/x/", "甲", purpose=" 說明  文字 ", group=" 工作 ", status="old", starred=True)
    b = add("https://b.com/", "乙", group="工作")
    c = add("https://claude.ai/artifact/JJZwu85foKMkyggSd5FtSe", "丙", group="ABC")
    add("http://a.com:80/x", "重複")
    add("https://d.com/", "丁", where=f"{L}{other}/", group="abc")
    add("https://e.com", "e\u0301 戊", group="")
    for body in ({}, {"url": "", "title": ""}, {"url": "ftp://x", "title": "x"}, {"url": "x", "title": "x" * 241, "purpose": "x" * 301, "group": "x" * 41, "status": "x", "starred": "x"}, {"url": None, "title": None, "purpose": None, "group": None, "status": None, "starred": None},
                 {"url": 5, "title": 6}, {"url": "https://u:p@x.com", "title": "x"}, {"url": "https://a b", "title": "x"}, {"url": "https://" + "x" * 2000, "title": "x"}, {"url": ["x"], "title": True}, "[]", "{"):
        side.do("POST", at + "items/", body)
    for wrong in (ZERO, "x"):
        for path, body in (("items/", {"url": "https://z.com", "title": "z"}), ("check/", {"urls": ["x"]}), ("import/", {"items": [{"url": "https://z.com", "title": "z"}]})):
            side.do("POST", f"{L}{wrong}/{path}", body)
        side.do("PUT", f"{L}{wrong}/groups/", {"groups": []})
    # 一個連結。
    item = f"{L}items/{a}/"
    for body in ({}, {"starred": False}, {"status": "broken"}, {"status": ""}, {"title": "新"}, {"title": "新", "revision": 0}, {"title": "新", "revision": 0}, {"title": "再新", "revision": 0}, {"purpose": "", "revision": 1}, {"url": "https://a.com/y", "revision": 2},
                 {"url": "https://b.com", "revision": 3}, {"url": "https://a.com/x", "revision": "3"}, {"url": "https://a.com/x/#z", "revision": 4}, {"group": "新分組"}, {"group": ""}, {"group": "abc"}, {"document": other}, {"document": ZERO}, {"document": "x", "connection": "x", "revision": -1},
                 {"document": None, "connection": None, "revision": None, "title": None}, {"connection": ZERO}, {"document": book, "group": "工作"}, {"title": " ", "url": ""}, {"url": "ftp://x"}, "[]"):
        side.do("PATCH", item, body)
    side.do("GET", at)
    add("https://a.com/y", "以前的網址")
    side.do("PATCH", f"{L}items/{ZERO}/", {"title": "x"})
    # 移除和復原。
    side.do("DELETE", item)
    for method in ("DELETE", "GET", "PATCH"):
        side.do(method, item, {"starred": True} if method == "PATCH" else None)
    add("https://a.com/x", "剛移除的")
    side.do("GET", at)
    side.do("POST", item + "restore/")
    side.do("POST", item + "restore/")
    side.do("DELETE", f"{L}items/{b}/")
    side.set(f"UPDATE linkbooks_linkitem SET deleted_at = now() - interval '25 hours' WHERE id = '{b}'")
    side.do("POST", f"{L}items/{b}/restore/")
    add("https://b.com/", "清掉後重加", group="工作")
    # 檢查和匯入。
    side.do("POST", at + "check/", {"urls": ["https://a.com/x", "https://new.com", "https://NEW.com/", "x", "", " https://a.com/y ", "https://d.com"]})
    for body in ({}, {"urls": []}, {"urls": [None, 5, True]}, {"urls": "x"}, {"urls": ["x" * 4001]}, {"urls": ["x"] * 201}):
        side.do("POST", at + "check/", body)
    good = [{"url": f"https://i{n}.com/", "title": f"匯入 {n}", "group": "匯入" if n % 2 else "", "starred": n == 1} for n in range(6)]
    side.do("POST", at + "import/", {"items": good + [{"url": "https://i0.com", "title": "x"}, {"url": "", "title": "x"}, {"url": "https://q.com", "title": ""}, {"url": "https://d.com/", "title": "x"}]})
    for body in ({"items": good}, {"items": good[:1]}, {"items": []}, {"items": [None, 5, {}, {"url": None, "title": "x" * 241, "group": "x" * 41, "starred": "x"}]}, {"items": good[:1] * 201}, {"items": {}}):
        side.do("POST", at + "import/", body)
    # 分組。
    groups = side.groups(book)
    rows = [{"id": group["id"], "name": group["name"]} for group in groups]
    for body in ({"groups": rows[::-1]}, {"groups": rows[1:]}, {"groups": rows + rows[:1]}, {"groups": [{**rows[0], "name": rows[1]["name"]}, {**rows[1], "name": rows[0]["name"]}, *rows[2:]]}, {"groups": [{"id": "x"}, None, 5]}, {}, {"groups": None}, {"groups": [{**row, "name": " "} for row in rows]}):
        side.do("PUT", at + "groups/", body)
    rows = [{"id": group["id"], "name": "合併" if at < 2 else group["name"]} for at, group in enumerate(side.groups(book))]
    side.do("PUT", at + "groups/", {"groups": rows})
    side.do("GET", at)
    side.do("GET", L + "shelf/")
    # 很多個連結。
    ids = list(side.ids(book).values())
    one, two, three = ids[:3]
    for body in ({}, {"items": []}, {"items": [{"id": one}, {"id": one}]}, {"items": [{"id": ZERO}]}, {"items": [{"id": "x", "status": "x", "document": "x", "group": 5}, None]}, {"items": [{"id": one, "group": "批次", "status": "old"}, {"id": two, "group": "批次"}, {"id": three, "group": ""}]},
                 {"items": [{"id": one, "document": other}, {"id": two, "document": other, "group": "ABC"}], "order": ["批次", "abc"]}, {"items": [{"id": one, "document": book}, {"id": two, "document": book, "group": ""}], "order": ["合併", "沒有的", " 批次 "]}, {"items": [{"id": one, "document": ZERO}]}, {"items": [{"id": one}], "order": ["", None, "x" * 41]}, {"items": [{"id": one}] * 501}):
        side.do("POST", L + "items/change/", body)
        side.do("GET", at)
    side.do("GET", f"{L}{other}/")
    for body in ({"ids": [one, two, ZERO]}, {"ids": []}, {"ids": ["x", None]}, {}, {"ids": [one, two, two]}, {"ids": [one]}):
        side.do("POST", L + "items/remove/", body)
    # 一起移除的連結時間相同，順序由隨機的 id 決定，所以錯開。
    side.set(f"UPDATE linkbooks_linkitem SET deleted_at = deleted_at - interval '1 minute' WHERE id = '{one}'")
    side.do("GET", at)
    link = sql(side.database, f"SELECT url FROM linkbooks_linkitem WHERE id = '{one}'").strip()
    add(link, "剛移除的又加", where=f"{L}{other}/")
    for body in ({"ids": [ZERO]}, {"ids": [one, two]}, {"ids": [two]}, {"ids": ["x"]}):
        side.do("POST", L + "items/restore/", body)
    side.do("POST", f"{L}items/{one}/restore/")
    for query in ("?q=%E5%8C%AF%E5%85%A5", "?q=com", "?q=%E5%8C%AF%E5%85%A5%201", "?q=%C3%A9", "?q=i1", "?q=%E6%88%91%E7%9A%84", "?q=com&category=uncategorized"):
        side.do("GET", L + "search/" + query)
    # 滿了，以及書在回收桶裡。
    side.set(f"""INSERT INTO linkbooks_linkitem (id, document_id, title, purpose, url, url_key, status, starred, created_at, content_updated_at, revision, sent_title, sent_purpose)
                 SELECT md5('l' || n)::uuid, '{other}', 't', '', 'https://full.com/' || n, md5('l' || n), 'active', false, now(), '2026-01-01', 0, '', '' FROM generate_series(1, 497) n""")
    for body in ({"items": [{"id": two, "document": other}, {"id": three, "document": other}]}, {"items": [{"id": n, "document": other} for n in side.ids(book).values()]}):
        side.do("POST", L + "items/change/", body)
    for n in range(3):
        add(f"https://more{n}.com", where=f"{L}{other}/")
    side.do("PATCH", f"{L}items/{c}/", {"document": other})
    side.do("DELETE", f"/api/documents/{other}/")
    add("https://d.com/", "在回收桶")
    side.do("GET", L + "shelf/")
    side.do("GET", f"{L}{other}/")
    side.do("GET", at)
    for body in ({"enabled": False}, {"enabled": False}, {}, {"enabled": "x"}):
        side.do("PUT", "/api/admin/linkbooks/", body)
    side.do("PATCH", item, {"starred": True})
    side.do("POST", L + "items/change/", {"items": [{"id": two}]})
    side.do("PUT", "/api/admin/linkbooks/", {"enabled": True})


theirs, mine, wrong = both(Books, reading, writing)
sys.exit(bool(wrong))
