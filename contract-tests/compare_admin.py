"""網站設定與管理中心。執行：contract-tests/admin.sh"""
import json
import re
import sys

from compare_media import Media
from pair import FILES, ZERO, both, sql

ADMIN = "/api/admin/"
SITE, STORAGE = "/api/site/", "/api/admin/storage/"
PUTS = [SITE + "notice/", SITE + "gallery/", SITE + "cover/", SITE + "wording/", STORAGE]
# 兩個資料庫的大小和磁碟剩餘空間本來就會不同。
SIZES = {"limit_bytes", "database_bytes", "counted_bytes", "database", "used", "share", "disk"}


class Admin(Media):
    def __init__(self, base):
        super().__init__(base)
        self.who = "rt-admin"

    def note(self, name, answer):
        try:
            body = json.loads(answer.raw)
        except ValueError:
            return super().note(name, answer)

        def clean(value):
            if isinstance(value, dict):
                return {key: type(one).__name__ if key in SIZES else clean(one) for key, one in value.items()}
            return [clean(one) for one in value] if isinstance(value, list) else value
        # 公告的 id 是更新的時間，只比格式。
        answer.text = re.sub(r'"id": "\d{10}\.\d{6}"', '"id": "TIME"', json.dumps(clean(body), ensure_ascii=False))
        answer.raw = answer.text.encode()
        return super().note(name, answer)


def people(side):
    for who in ("rt-admin", "rt-editor", "rt-viewer"):
        side.who = who
        side.do("GET", SITE)
        side.do("PATCH", SITE, {})
        side.do("GET", STORAGE)
        for path in PUTS:
            side.do("PUT", path, {})
            side.do("GET", path)
            side.do("POST", path, {})
    side.who = "rt-admin"


def site(side):
    for body in ({"name": " 新 名稱 ", "tagline": "  介紹 "}, {"name": " ", "tagline": ""}, {"name": "x" * 61, "tagline": "x" * 161},
                 {"name": None, "tagline": 3}, {"name": "Hub"}, {"name": "Hub", "tagline": ""}, [], "x"):
        side.do("PATCH", SITE, body)
    good = {"enabled": True, "text": " 公告  內容 ", "level": "info"}
    links = ["", "/app/", "//a.com", "/a\\b", "https://a.com/x?y#z", "http://a", "http://localhost", "javascript:x", "ftp://a.com", "http://[::1]/",
             "http://[::g]/", "http://user:pw@例子.測試/", "http://a.com:99999", "http://a.com:999999", "http://-a.com", "http://1.2.3.4",
             "http://1.2.3.400", "http://a b.com", " https://a.com ", "HTTP://A.COM", "http://a.com.", "http://a..com", "http://a?b@c.com", "x" * 301, None, 5]
    for link in links:
        side.do("PUT", PUTS[0], {**good, "link": link})
    times = ["2030-01-01T00:00:00Z", "2020-01-01T00:00:00+08:00", "2030-06-01T10:00", "2030-01-01", "", "x", 5, None]
    for start in times:
        for end in times[:4] + [None]:
            side.do("PUT", PUTS[0], {**good, "starts_at": start, "ends_at": end})
    for body in ({"enabled": True, "text": " ", "level": "info"}, {"enabled": False, "text": "", "level": "urgent"}, {"enabled": False, "text": "", "level": "x"},
                 {"enabled": True, "text": "x" * 121, "level": "warning"}, good, good, {**good, "enabled": "maybe"}):
        side.do("PUT", PUTS[0], body)
        side.do("GET", SITE)


def looks(side):
    good = {"effect": "zoom", "speed": "slow", "backdrop": 60, "layout": "grid", "member_download": False, "respect_reduced_motion": False}
    for more in ({}, {}, {"interval": 8}, {"interval": "12"}, {"interval": 4}, {"interval": None}, {"interval": True}, {"backdrop": 59}, {"backdrop": 101},
                 {"backdrop": "x"}, {"backdrop": 100}, {"layout": ""}, {"layout": "carousel"}, {"effect": "x", "speed": 3}, {"member_download": "yes"}):
        side.do("PUT", PUTS[1], {**good, **more})
    for ratio in ("3:2", "3:2", "16:10", "1:1", None, "4:3"):
        side.do("PUT", PUTS[2], {"ratio": ratio})
    good = {"kind": "album", "eyebrow": " 上面 ", "eyebrow_hidden": True}
    for more in ({}, {}, {"kind": "x"}, {"eyebrow": "x" * 21}, {"eyebrow": ""}, {"kind": "auto", "eyebrow_hidden": False}, {"eyebrow_hidden": None}):
        side.do("PUT", PUTS[3], {**good, **more})


def storage(side):
    gb = 1024 ** 3
    for body in ({"limit": gb}, {"limit": gb}, {"limit": gb - 1}, {"limit": 1024 ** 5}, {"limit": 1024 ** 5 + 1}, {"limit": "x"}, {"limit": None}, {"limit": 50 * gb},
                 {"file_limits": {}}, {"file_limits": None}, {"file_limits": []}, {"file_limits": {"image": 20, "video": 1024}},
                 {"file_limits": {"image": 10, "markdown": None, "html": 100}}, {"file_limits": {"image": 31, "video": 9, "html": "x"}},
                 {"limit": None, "file_limits": {"image": None, "video": None, "html": 50}}):
        side.do("PUT", STORAGE, body)
        side.do("GET", STORAGE)


def records(side):
    people = sql(side.database, "SELECT id FROM users_user ORDER BY username").split()
    for who in ("rt-viewer", "rt-editor", "rt-admin"):
        side.who = who
        for path in ("about/", "getting-started/", "audit/"):
            side.do("GET", ADMIN + path)
            side.do("POST", ADMIN + path, {})
    kinds = ("account", "signin", "document", "publish", "trash", "deletion", "x", "")
    for kind in kinds:
        for more in ("", "&page=2", "&signins=false", f"&actor={people[0]}", f"&member={people[0]}", "&since=2026-12-01", "&until=2026-12-20T00:00:00Z"):
            # 成員只有帳號紀錄，和文件的分類一起用時 Django 版會出錯（500），Rust 版回空的清單。
            if "member" not in more or kind not in ("document", "publish", "trash", "deletion"):
                side.do("GET", f"{ADMIN}audit/?category={kind}{more}")
    for query in ("signins=false", "signins=x", "signins=", "page=0", "page=201", "page=200", "page=x", "page=", "actor=x", f"actor={ZERO}", "actor=",
                  "since=x", "since=", "since=2026-12-20&until=2026-12-28", *(f"member={one}" for one in people[:6])):
        side.do("GET", f"{ADMIN}audit/?{query}")


def broken(side):
    """故意弄壞的連結：不存在、在回收桶、屬於別份文件、程式碼裡的、連結本、公開文章連到沒公開的。"""
    def one(query):
        return sql(side.database, query).strip()
    plain = "SELECT id FROM documents_document WHERE format = 'md' AND presentation = 'article'"
    trashed, image, video = one(plain + " AND is_trashed ORDER BY id LIMIT 1"), one("SELECT id FROM documents_documentimage ORDER BY id LIMIT 1"), one("SELECT id FROM documents_documentvideo ORDER BY id LIMIT 1")
    book, hidden = one("SELECT id FROM documents_document WHERE presentation = 'links' ORDER BY id LIMIT 1"), one(plain + " AND NOT is_trashed AND id NOT IN (SELECT document_id FROM documents_articlepublication) ORDER BY id LIMIT 1")
    owned = one("SELECT i.id FROM documents_documentimage i JOIN documents_document d ON d.id = i.document_id WHERE d.is_trashed ORDER BY i.id LIMIT 1") or ZERO
    text = f"""# 標題
[壞的](/app/docs/{ZERO}/) 和 [回收桶](/read/{trashed}/)、[ ](/read/{ZERO}/)
/app/docs/{ZERO}/ <http://localhost:18080/articles/{ZERO}/?a#b> https://example.com/articles/{ZERO}/
`/app/docs/{ZERO}/` ``x ` /app/docs/{ZERO}/``
```
/app/docs/{ZERO}/ 中文
```
中文 ![圖](/api/images/{image}/) ![](/api/images/{ZERO}/) ![桶](/api/images/{owned}/) /api/videos/{video}/ /api/videos/{ZERO}/
[書]( </app/docs/{book}/>) [沒公開](/app/docs/{hidden}/#x) [大寫](/APP/docs/{hidden.upper()}/)
~~~
/app/docs/{ZERO}/
~~~
/app/docs/{ZERO}/ 還在程式碼裡"""
    side.who = "rt-admin"
    ids = []
    for title in ("壞連結乙", "壞連結甲"):
        made = side.send("/api/documents/", f"{title}.md", text.replace("# 標題", f"# {title}").encode())
        assert "id" in made, made
        ids.append(made)
    side.do("POST", f"/api/documents/{ids[0]['id']}/publication/", {"version": ids[0]["current_version"]["id"], "title": ids[0]["title"]})
    for on in ("true", "false"):
        side.set(f"UPDATE mistakes_mistakesettings SET enabled = {on}")
        for who in ("rt-admin", "rt-editor", "rt-viewer"):
            side.who = who
            found = side.do("GET", ADMIN + "broken-links/")
            assert who == "rt-viewer" or found["summary"]["broken"] >= 10, found.get("summary")
            side.do("POST", ADMIN + "broken-links/", {})
    side.look(ADMIN + "broken-links/", who="訪客")


def system(side):
    """故意製造問題，看警告和維護的結果。"""
    path, root = ADMIN + "system/", FILES / side.folder / "documents"
    for table in ("faces_facesettings", "faces_faceservicestate", "backups_backupstate", "backups_backupschedule", "messaging_telegramconfig", "messaging_messengerstate"):
        assert sql(side.database, f"SELECT count(*) FROM {table}").strip() in "01"
    for who in ("rt-viewer", "rt-editor", "rt-admin"):
        side.who = who
        side.do("GET", path)
        side.do("PUT", path, {})
        side.do("GET", path + "maintenance/")
        if who != "rt-admin":
            side.do("POST", path + "maintenance/", {})
    now, old = "now()", "now() - interval '80 days'"

    def job(status, error, at):
        side.set(f"INSERT INTO backups_backupjob (kind, status, step, source, name, error, options, created_at, finished_at) VALUES ('create', '{status}', 'finish', 'admin', '', '{error}', '{{}}', now(), {at})")
    job("failed", "空間不足。", now)
    side.do("GET", path)
    job("running", "", "NULL")
    side.do("GET", path)
    job("done", "", "now() + interval '1 second'")
    for seen in (old, now):
        side.set(f"UPDATE backups_backupstate SET worker_seen_at = {seen}")
        side.set(f"UPDATE backups_backupschedule SET enabled = true, every = 'month', last_ok_at = {seen}")
        for bot in ("invalid", "error", "ok"):
            side.set(f"UPDATE messaging_messengerstate SET seen_at = {seen}, bot_status = '{bot}'")
            side.set("UPDATE messaging_telegramconfig SET token_encrypted = '" + ("bad" if bot == "error" else "") + "'")
            for ai in ("unreachable", "model_missing", "ok"):
                side.set(f"UPDATE faces_faceservicestate SET seen_at = {seen}, ai_state = '{ai}'")
                side.set("UPDATE faces_facesettings SET enabled = " + ("false" if bot == "ok" else "true"))
                side.do("GET", path)
    for share in (1.0, 1.05, 1.2, 1.5):
        used = int(sql(side.database, "SELECT pg_database_size(current_database()) + (SELECT sum(size) FROM documents_version) + (SELECT sum(size) FROM documents_documentimage) + (SELECT coalesce(sum(size), 0) FROM documents_documentvideo)"))
        side.set(f"UPDATE documents_sitesettings SET storage_limit = {int(used * share)}")
        side.do("GET", path)
    side.set("UPDATE documents_sitesettings SET storage_limit = NULL")
    # 壞掉的檔案、沒有索引的版本、過期沒用的圖片和影片、等待刪除的文件。
    live = sql(side.database, "SELECT v.path FROM documents_version v JOIN documents_document d ON d.current_version_id = v.id WHERE NOT d.is_trashed ORDER BY v.path LIMIT 4").split()
    (root / live[0]).unlink()
    (root / live[1]).write_bytes(b"\xff\xfe")
    side.set("UPDATE documents_version SET search_text = NULL WHERE path IN (" + ", ".join(f"'{one}'" for one in live) + ")")
    side.set("UPDATE documents_documentimage SET uploaded_at = now() - interval '2 days'")
    side.set("UPDATE documents_documentvideo SET uploaded_at = now() - interval '2 days'")
    gone = "11111111-1111-4111-8111-111111111111"
    for folder in ("versions", "images"):
        (root / folder / gone).mkdir(parents=True)
        (root / folder / gone / "x").write_text("x")
    side.set(f"INSERT INTO documents_pendingdocumentdeletion (document_id, created_at) VALUES ('{gone}', now())")
    extra = root / "versions" / "22222222-2222-4222-8222-222222222222"
    extra.mkdir()
    (extra / "多的").write_text("x")
    for _ in range(2):
        side.do("GET", path)
        side.do("POST", path + "maintenance/", {})
    side.do("GET", path)
    side.do("GET", ADMIN + "audit/?category=account")


_, _, wrong = both(Admin, records, broken, people, site, looks, storage, system)
sys.exit(bool(wrong))
