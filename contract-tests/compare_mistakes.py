"""錯題本的操作。執行：contract-tests/mistakes.sh"""
import sys

from compare_media import Media, save, scene
from pair import ZERO, both, sql

M = "/api/mistakes/"


class Notebook(Media):
    def add(self, book, seed, **fields):
        """seed 決定照片的樣子，同一個數字就是同一張。"""
        return self.send(f"{M}books/{book}/items/", "a.png", photo(seed), **fields).get("id")


def photo(seed):
    return save(scene((200 + seed, 150)), "PNG")


def reading(side):
    books = sql(side.database, "SELECT id FROM documents_document WHERE presentation = 'mistakes' ORDER BY 1").split()
    items = sql(side.database, "SELECT id FROM mistakes_mistakeitem ORDER BY 1").split()
    plain = sql(side.database, "SELECT id FROM documents_document WHERE presentation = 'article' ORDER BY 1 LIMIT 1").strip()
    category = sql(side.database, "SELECT category_id FROM documents_document WHERE presentation = 'mistakes' AND category_id IS NOT NULL ORDER BY 1 LIMIT 1").strip() or ZERO
    for on in ("true", "false", "true"):
        side.set(f"UPDATE mistakes_mistakesettings SET enabled = {on}")
        for who in ("rt-admin", "rt-editor", "rt-viewer"):
            side.who = who
            side.do("GET", M)
            for book in (*books, plain, ZERO, "x"):
                side.do("GET", f"{M}books/{book}/")
            for item in (*items, ZERO):
                side.do("GET", f"{M}items/{item}/")
            for query in ("", "?q=", "?stars=3", "?stars=6&page=0&reason=x&unlearned=x&category=", "?unlearned=true", "?unlearned=0", "?reason=careless", "?category=uncategorized", f"?category={category}", "?category=x", "?category=%20", "?page=2", "?page=1000001", "?q=%00", "?q=a%25"):
                side.do("GET", f"{M}find/{query}")
            side.do("GET", "/api/admin/mistakes/")
            side.do("POST", f"{M}books/", {"title": "x"} if who == "rt-viewer" or on == "false" else {})
    side.do("DELETE", M)
    side.look(M, who="訪客")
    side.look(f"{M}items/{items[0]}/", who="訪客")


def writing(side):
    side.who = "rt-editor"
    book = side.do("POST", f"{M}books/", {"title": " 數學  錯題 ", "presentation": "gallery"})["id"]
    other = side.do("POST", f"{M}books/", {"title": "英文"})["id"]
    for body in ({"title": " "}, {"title": "x" * 241}, {"title": "x", "category": ZERO}, "{"):
        side.do("POST", f"{M}books/", body)
    at = f"{M}books/{book}/"
    a = side.add(book, 1)
    b = side.add(book, 2, stars="3", reason="careless", note=" e\u0301 100%_粗心 ")
    c = side.add(book, 3, stars="0", reason="", note="")
    side.add(book, 2)  # 同一張
    d = side.add(other, 2, note="另一本可以有同一張")
    for fields in ({"stars": "6"}, {"stars": ""}, {"stars": "x", "reason": "x", "note": "字" * 5001}, {"note": "字" * 5000}):
        side.add(book, 4 + len(fields), **fields)
    side.send(at + "items/")
    side.send(at + "items/", stars="9")
    side.send(at + "items/", "a.png", b"hello")
    side.do("POST", at + "items/", {"stars": 1})
    side.do("POST", at + "items/", {"stars": None, "note": None, "reason": None})
    for wrong in (ZERO, "x", sql(side.database, "SELECT id FROM documents_document WHERE presentation = 'article' ORDER BY 1 LIMIT 1").strip()):
        side.send(f"{M}books/{wrong}/items/", "a.png", photo(1))
        side.do("PUT", f"{M}books/{wrong}/order/", {"items": []})
    side.do("GET", at)
    # 修改。
    item = f"{M}items/{b}/"
    for body in ({}, {"stars": 5}, {"stars": 5}, {"rotation": 90}, {"rotation": "180", "reason": "other"}, {"rotation": 45}, {"note": "新筆記"}, {"note": "新筆記", "note_revision": 0}, {"note": "更新", "note_revision": 0}, {"note": "更新", "note_revision": 1},
                 {"note": "更新", "note_revision": 0, "stars": 1}, {"note": " e\u0301", "note_revision": "2"}, {"stars": None, "reason": None, "note": None, "rotation": None, "note_revision": None}, {"note_revision": -1}, {"stars": 9, "note": "x"}, {"note": "", "note_revision": 3}, {"reason": ""}, "[]"):
        side.do("PATCH", item, body)
    for who in ("rt-viewer", "rt-admin"):
        side.who = who
        for body in ({"learned": True}, {"learned": True}, {"learned": "no"}, {}, {"learned": None}):
            side.do("PUT", item + "learned/", body)
        for method, path, body in (("PATCH", item, {"stars": 2}), ("PUT", at + "order/", {"items": [c, b, a]}), ("POST", item + "restore/", None), ("DELETE", f"{M}items/{ZERO}/", None), ("PUT", f"{M}items/{ZERO}/learned/", {"learned": True})):
            side.do(method, path, body)
        side.send(item + "photo/", "a.png", photo(9))
        side.do("GET", at)
    # 順序。
    side.who = "rt-editor"
    rows = [row["id"] for row in side.do("GET", at)["items"]]
    for ids in (rows[::-1], rows[::-1], rows[1:], rows + [ZERO], rows[:-1] + rows[:1], ["x", None], [str(ZERO)] * 501, None, "x", []):
        side.do("PUT", at + "order/", {"items": ids})
    side.do("PUT", at + "order/", {})
    side.do("GET", at)
    # 換照片。
    side.send(item + "photo/", "a.png", photo(9))
    side.send(item + "photo/", "a.png", photo(1))
    side.do("PATCH", item, {"rotation": 270})
    side.send(item + "photo/", "a.png", photo(10))
    side.send(item + "photo/")
    side.send(f"{M}items/{ZERO}/photo/", "a.png", photo(9))
    side.send(f"{M}items/{ZERO}/photo/")
    # 移除和復原。
    side.do("DELETE", item)
    side.do("DELETE", item)
    side.do("GET", item)
    side.do("PATCH", item, {"stars": 1})
    side.do("GET", at)
    side.do("POST", item + "restore/")
    side.do("POST", item + "restore/")
    side.do("DELETE", item)
    side.add(book, 10)  # 照片又被別題用了
    side.do("POST", item + "restore/")
    side.do("DELETE", f"{M}items/{a}/")
    side.set(f"UPDATE mistakes_mistakeitem SET deleted_at = now() - interval '25 hours' WHERE id = '{a}'")
    side.do("POST", f"{M}items/{a}/restore/")
    side.do("GET", at)
    for query in ("?q=%E5%8F%A6%E4%B8%80%E6%9C%AC", "?q=100%25_", "?q=%E8%8B%B1%E6%96%87", "?stars=1", "?unlearned=1&reason=careless", "?q=%C3%A9"):
        side.do("GET", M + "find/" + query)
    # 滿了。
    side.do("DELETE", f"{M}items/{d}/")
    side.set(f"""INSERT INTO documents_documentimage (id, sha256, format, width, height, size, created_at, document_id, uploaded_at)
                 SELECT md5('x' || n)::uuid, md5('a' || n) || md5('b' || n), 'png', 1, 1, 1, now(), '{other}', now() FROM generate_series(1, 500) n;
                 INSERT INTO mistakes_mistakeitem (id, document_id, image_id, position, stars, learned, reason, note, note_revision, rotation, created_at, updated_at)
                 SELECT md5('y' || n)::uuid, '{other}', md5('x' || n)::uuid, n + 5, 0, false, '', '', 0, 0, now(), now() FROM generate_series(1, 500) n""")
    side.add(other, 20)
    side.do("POST", f"{M}items/{d}/restore/")
    side.do("GET", f"{M}find/?page=3")
    side.set("DELETE FROM mistakes_mistakeitem WHERE document_id = '" + other + "' AND position > 7")
    side.do("POST", f"{M}items/{d}/restore/")
    side.do("DELETE", f"/api/documents/{other}/")
    side.do("GET", f"{M}items/{d}/")
    side.do("GET", f"{M}books/{other}/")
    side.do("GET", f"{M}find/?page=2")
    side.who = "rt-admin"
    for body in ({"enabled": False}, {"enabled": False}, {}, {"enabled": None}, {"enabled": "x"}):
        side.do("PUT", "/api/admin/mistakes/", body)
    side.do("PATCH", item, {"stars": 1})
    side.do("PUT", "/api/admin/mistakes/", {"enabled": True})
    side.set("DELETE FROM mistakes_mistakesettings")
    side.do("GET", "/api/admin/mistakes/")
    side.do("GET", M)
    side.do("PUT", "/api/admin/mistakes/", {"enabled": False})


theirs, mine, wrong = both(Notebook, reading, writing)
sys.exit(bool(wrong))
