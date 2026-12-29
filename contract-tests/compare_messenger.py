"""messenger 服務：綁定、傳照片、錯題本、留言按鈕、重送和定期檢查。執行：contract-tests/messaging.sh photos 和 service"""
import atexit
import hashlib
import json
import os
import re
import subprocess
import sys
import time
import urllib.request

from bot import Bot
from compare_media import save, scene
from pair import FILES, WORD, ZERO, both, sql

API = os.environ["TELEGRAM_API_BASE"]
COMMENT = "00000000-0000-4000-8000-0000000000%02d"
NOW_HOUR = r'"\d{4}-\d\d-\d\dT\d\d": '


class Service(Bot):
    """一邊的 messenger。兩邊用不同的 token，才各有自己的收件匣；bot 的名稱相同。"""

    def __init__(self, base):
        super().__init__(base)
        self.token = f"111000000{1 if self.folder == 'django' else 2}:{'a' * 35}"
        self.pushed, self.process, self.number = 0, None, 100

    def plain(self, text):
        return super().plain(re.sub(NOW_HOUR, '"HOUR": ', text))

    def control(self, **body):
        urllib.request.urlopen(urllib.request.Request(f"{API}/control/{self.token}", data=json.dumps(body).encode(), method="POST"), timeout=5).close()

    def calls(self):
        with urllib.request.urlopen(f"{API}/control/{self.token}", timeout=5) as answer:
            return json.load(answer)

    def start(self):
        if self.folder == "django":
            subprocess.run(["docker", "exec", "-d", f"km-rust-{os.environ['PAIR']}-django", "sh", "-c",
                            "echo $$ > /tmp/hub-mail/.pid; exec python manage.py messenger > /tmp/hub-mail/.log 2>&1"], check=True)
            return
        password = os.environ["POSTGRES_PASSWORD"]
        if not self.process:
            atexit.register(lambda: self.process.kill())
        self.process = subprocess.Popen([os.environ["KM_BINARY"], "messenger"], stdout=open(FILES / "messenger.log", "a"), stderr=subprocess.STDOUT, env={
            **os.environ, "DATABASE_URL": f"postgres://hub:{password}@127.0.0.1:15433/{self.database}",
            "DOCUMENT_STORAGE": str(FILES / "rust/documents"), "STATE_DIR": str(FILES / "rust/state"), "MAIL_DIR": str(FILES / "rust/mail")})

    def stop(self):
        if self.folder == "django":
            subprocess.run(["docker", "exec", f"km-rust-{os.environ['PAIR']}-django", "sh", "-c",
                            "kill $(cat /tmp/hub-mail/.pid); while kill -0 $(cat /tmp/hub-mail/.pid) 2>/dev/null; do sleep 0.1; done"], check=True)
        else:
            self.process.terminate()
            self.process.wait()

    def restart(self):
        self.stop()
        self.start()

    def wait(self, what, ready=None):
        """等到訊息都讀完、該送的都送出，再記下對 Telegram 的每一次呼叫。"""
        query = f"""SELECT (SELECT offset_bot = 'bot_one' AND update_offset = {self.pushed + 1} FROM messaging_messengerstate) OR {self.pushed} = 0,
            NOT EXISTS (SELECT 1 FROM messaging_outbox WHERE status = 'pending' AND next_attempt_at <= now()),
            NOT EXISTS (SELECT 1 FROM messaging_pendingphoto), {ready or 'true'}"""
        for _ in range(150):
            if sql(self.database, query).strip() == "t|t|t|t":
                break
            time.sleep(0.1)
        else:
            raise AssertionError(f"{self.folder} 等不到：{what} {sql(self.database, query)}")
        time.sleep(0.1)
        calls = self.calls()
        self.control(clear=True)
        self.steps.append((what, f"{len(calls)} 次呼叫"))
        for method, body in calls:
            body = dict(body)
            body.pop("link_preview_options", None)
            if "reply_markup" in body:
                body["reply_markup"] = json.dumps(body["reply_markup"], ensure_ascii=False, sort_keys=True)
            text = json.dumps(body, ensure_ascii=False, sort_keys=True)
            self.steps.append((f"{what} {method}", self.plain(re.sub(r"comment:undo:[\w-]{22}", "comment:undo:CODE", text))))
        return calls

    def tables(self):
        # 資料在表裡的順序兩邊不一定相同，先照建立的時間編號。
        for table in ("documents_category", "documents_document", "documents_documentimage", "documents_version", "mistakes_mistakeitem"):
            order = "id" if table == "documents_category" else "created_at"
            self.plain(sql(self.database, f"SELECT row_to_json(t)->>'id', row_to_json(t)->>'sha256' FROM {table} t ORDER BY {order}"))
        return super().tables()

    # ---- 要傳給 bot 的東西 ----
    def push(self, what, *updates, **more):
        self.pushed += len(updates)
        self.control(updates=list(updates), **more)
        return self.wait(what)

    def message(self, person=5001, chat=None, **fields):
        self.number += 1
        names = {"first_name": "安", "last_name": "森 <b>", "username": "anson"} if person == 5001 else {"first_name": f"人{person}"}
        return {"message": {"message_id": self.number, "from": {"id": person, "is_bot": False, **names}, "chat": chat or {"id": person, "type": "private"}, **fields}}

    def press(self, data, person=5001, text="原本的 <訊息>", **more):
        return {"callback_query": {"id": "press", "from": {"id": person}, "data": data, "message": {"message_id": 77, "chat": {"id": person, "type": "private"}, "text": text}, **more}}

    def code(self, code, who="rt-admin", minutes=10):
        self.set(f"INSERT INTO messaging_linkcode (user_id, code_hash, created_at, expires_at) SELECT id, '{hashlib.sha256(code.encode()).hexdigest()}', now(), "
                 f"now() + interval '{minutes} minutes' FROM users_user WHERE username = '{who}'")


def linking(side):
    side.do("PUT", "/api/admin/messaging/token/", {"token": side.token, "password": WORD})
    side.set("DELETE FROM messaging_telegramlink")
    side.set("DELETE FROM messaging_outbox")
    side.control(reset=True)
    side.start()
    side.wait("啟動", "(SELECT bot_status = 'ok' FROM messaging_messengerstate)")
    hi, group = side.message, {"id": -5, "type": "group"}
    side.push("陌生人", hi(7001, text="你好"), hi(7001, text="/start"), hi(7001, text="/start 不對的代碼"), hi(7002, photo=[{"file_id": "a"}]), hi(7001, group, text="群組"),
              {"message": {"from": {"id": 1, "is_bot": True}, "chat": {"id": 1, "type": "private"}, "text": "bot"}}, {"message": {}}, {"edited_message": {}}, side.press("album:new", 7001), side.press("comment:x", 7001))
    side.push("一分鐘內很多則", *[hi(7003, text=str(number)) for number in range(25)])
    for code, who, minutes in (("first", "rt-admin", 10), ("late", "rt-admin", 0), ("editor", "rt-editor", 10), ("again", "rt-admin", 10), ("other", "rt-admin2", 10), ("back", "rt-admin", 10), ("same", "rt-admin", 10)):
        side.code(code, who, minutes)
    side.push("綁定", hi(text="/start late"), hi(text="/start editor"), hi(text="/start first", chat=group), hi(text="/start first"), hi(text="/start first"), hi(text="/start"), hi(text="哈囉"), hi(text="/help"), hi(text=""), hi(text="  "))
    side.push("改綁", hi(5002, text="/start   again"), hi(text="還在嗎"), hi(5002, text="/start other"), hi(text="/start back"), hi(text="/start same"))
    side.do("GET", "/api/admin/messaging/")


def albums(side):
    hi, press = side.message, side.press
    side.push("相簿", hi(text="/album"), hi(text="/album 沒有這本"), hi(text="/album %"), hi(text="/albums a"), press("album:x"), press(f"album:{ZERO}"), press("layout:x"), press(f"layout:{ZERO}:grid"), press("nothing"), press("album:search"))
    side.push("搜尋", hi(text="相"), hi(text="沒有在等"))
    side.push("取消等待", press("album:new"), hi(text="/help"), hi(text="不是名稱"))
    side.push("過期的等待", press("album:new"))
    side.set("UPDATE messaging_telegramlink SET awaiting_until = now() - interval '1 second'")
    side.push("過期的名稱", hi(text="太晚了"))
    side.push("新相簿", press("album:new"), hi(text="  旅行   <2026> " + "長" * 130))
    side.push("再一本", press("album:new"), hi(text="第二本"))
    album = sql(side.database, "SELECT id FROM documents_document WHERE title = '第二本'").strip()
    side.push("版面", press(f"layout:{album}:grid"), press(f"layout:{album}:x"), press(f"layout:{album}:default"), press(f"layout:{album}:masonry"), hi(text="/album"))
    pictures = {f"photos/p{number}": save(scene((400 + number, 300)), "JPEG" if number % 2 else "PNG").hex() for number in range(8)}
    side.control(files={**pictures, "photos/bad": b"not a picture".hex(), "photos/empty": ""})
    size = lambda name, width=400: {"file_id": name, "width": width, "height": 300, "file_size": width}  # noqa: E731
    photo = lambda name, **more: hi(photo=[size("small", 90), size(name), size("middle", 200)], **more)  # noqa: E731
    side.push("一批照片", photo("p1", media_group_id="g1", caption="第一張 [說明]\n第二行"), photo("p2", media_group_id="g1"), hi(document={"file_id": "p3", "mime_type": "image/png", "file_size": 9}, media_group_id="g1"))
    side.push("單張", photo("p4", caption="單張"))
    side.push("有問題的", photo("bad", media_group_id="g2"), photo("empty", media_group_id="g2"), photo("gone", media_group_id="g2"), photo("p5", media_group_id="g2"))
    side.push("都不行", photo("bad"))
    side.push("不支援", hi(video={"file_id": "v"}), hi(document={"file_id": "d", "mime_type": "application/pdf"}), hi(sticker={"file_id": "s"}), hi(photo=[{"file_id": "big", "file_size": 21 * 1024 * 1024}]), hi(photo=[]), hi(photo=[{"width": 1}]))
    side.push("改版面", press(f"layout:{album}:carousel"))
    side.set(f"UPDATE documents_document SET is_trashed = true, trashed_at = now() WHERE id = '{album}'")
    side.push("相簿刪除了", photo("p6"), press(f"album:{album}"), hi(text="/album"))
    other = sql(side.database, "SELECT id FROM documents_document WHERE title LIKE '旅行%'").strip()
    side.set(f"UPDATE messaging_telegramconfig SET default_album_id = '{other}'")
    side.push("預設相簿", photo("p6"), hi(text="/album"))
    side.push("切換前先加入", photo("p7", media_group_id="g3"), press(f"album:{other}"))
    side.set("UPDATE messaging_telegramlink SET uploads_count = 200")
    side.push("今天的上限", photo("p1"))
    side.set("UPDATE messaging_telegramlink SET uploads_day = uploads_day - 1")
    side.push("隔天", photo("p1"))
    side.set("UPDATE messaging_telegramconfig SET uploads_enabled = false")
    side.push("沒有開放", photo("p1"))
    side.set("UPDATE messaging_telegramconfig SET uploads_enabled = true")
    side.pictures_sent = photo


def notebooks(side):
    hi, press, photo = side.message, side.press, side.pictures_sent
    book = sql(side.database, "SELECT id FROM documents_document WHERE presentation = 'mistakes' AND NOT is_trashed ORDER BY id LIMIT 1").strip()
    side.set("INSERT INTO mistakes_mistakesettings (id, enabled) VALUES (1, false) ON CONFLICT (id) DO UPDATE SET enabled = false")
    side.push("沒有開放錯題本", hi(text="/mistake"), press(f"mistake:{book}"), hi(text="/help"))
    side.set("UPDATE mistakes_mistakesettings SET enabled = true")
    side.push("錯題本", hi(text="/help"), hi(text="/mistake"), hi(text="/mistakes 沒有"), hi(text="/mistake a"), hi(text="/mistakex"), press("mistake:x"), press(f"mistake:{book}"), hi(text="/mistake"), hi(text="/album"), press("mistake:search"))
    side.push("搜尋錯題本", hi(text="%"))
    side.push("三題", photo("p1", media_group_id="m1", caption="筆記 é"), photo("p2", media_group_id="m1"), hi(document={"file_id": "p3", "mime_type": "image/png"}, media_group_id="m1"))
    side.push("重複的", photo("p1", media_group_id="m2"), photo("p4", media_group_id="m2"))
    side.push("一題", photo("p5"))
    for number in range(7):
        side.do("POST", "/api/mistakes/books/", {"title": f"第 {number} 本"})
    side.push("很多本", hi(text="/mistake"), hi(text="/mistake 本"))
    side.set(f"UPDATE documents_document SET is_trashed = true, trashed_at = now() WHERE id = '{book}'")
    side.push("錯題本刪除了", photo("p6"), hi(text="/mistake"), press(f"mistake:{book}"))
    side.set("UPDATE mistakes_mistakesettings SET enabled = false")
    side.push("關閉之後", photo("p6"))


def commenting(side):
    press = side.press
    document = sql(side.database, "SELECT id FROM documents_document WHERE NOT is_trashed AND presentation = 'article' ORDER BY id LIMIT 1").strip()
    side.set("DELETE FROM comments_comment")
    side.set("UPDATE comments_commentsettings SET enabled = true, review = 'first'")
    side.set("INSERT INTO comments_visitor (id, token_hash, name, created_at, last_seen_at) OVERRIDING SYSTEM VALUE VALUES (9001, 'bot-test-1', '路人', now(), now()), (9002, 'bot-test-2', '路人', now(), now())")
    for number, visitor, status, parent in ((1, 9001, "pending", None), (2, 9001, "pending", 1), (3, 9002, "pending", None), (4, 9002, "approved", None), (5, 9002, "pending", 4)):
        above = f"'{COMMENT % parent}'" if parent else "NULL"
        side.set(f"INSERT INTO comments_comment (id, reply_to_deleted, visitor_name, text, text_hash, has_link, status, created_at, document_id, parent_id, visitor_id) VALUES "
                 f"('{COMMENT % number}', false, '路人 <{visitor}>', '留言 {number} & ' || repeat('很長', {number * 40}), 'x{number}', false, '{status}', now(), '{document}', {above}, {visitor})")
    one = lambda action, number: press(f"comment:{action}:{COMMENT % number}")  # noqa: E731
    undo = lambda calls: next(body["reply_markup"]["inline_keyboard"][0][0]["callback_data"] for method, body in reversed(calls) if method == "editMessageText" and "undo" in str(body))  # noqa: E731
    side.push("不懂的按鈕", press("comment:"), press("comment:x:y"), press("comment:approve:x"), press("comment:block:" + COMMENT % 1), press("comment:undo:x"), press("comment:undo:x", text=""), one("approve", 99))
    calls = side.push("核准", one("approve", 1))
    side.push("再按一次", one("approve", 1), one("delete", 1))
    side.push("有回覆就不能復原", press(undo(calls)), press(undo(calls)))
    calls = side.push("核准沒有回覆的", one("approve", 3))
    side.push("復原核准", press(undo(calls)))
    calls = side.push("刪除", one("delete", 3))
    side.push("刪除了又核准", one("approve", 3))
    side.push("復原刪除", press(undo(calls)))
    calls = side.push("核准回覆", one("approve", 5))
    side.set("DELETE FROM comments_comment WHERE id = '" + COMMENT % 5 + "'")
    side.push("復原已經不在的", press(undo(calls)))
    side.push("改不了訊息", one("delete", 3), fail={"editMessageText": [[400, "message is not modified", None]]})
    side.set("UPDATE documents_sitesettings SET require_admin_mfa = true")
    side.push("需要雙因素驗證", one("delete", 2))
    side.set("UPDATE documents_sitesettings SET require_admin_mfa = false")


def sending(side):
    add = lambda event, name="rt-admin", chat=5001, count=1, attempts=0: side.set(  # noqa: E731
        f"INSERT INTO messaging_outbox (user_id, chat_id, event, summary, text, status, attempts, next_attempt_at, error, created_at) "
        f"SELECT u.id, {chat}, '{event}', '{event}', '內容' || n, 'pending', {attempts}, now(), '', now() + n * interval '1 ms' FROM users_user u, generate_series(1, {count}) n WHERE username = '{name}'")
    later = "(SELECT json_agg(extract(epoch FROM next_attempt_at - now())::int / 20 ORDER BY id) FROM messaging_outbox WHERE status = 'pending')"
    side.set("DELETE FROM messaging_outbox")
    for failure in ([403, "Forbidden: bot was blocked", None], [400, "", None], [429, "Too Many Requests", 600], [500, "Internal", None]):
        side.control(fail={"sendMessage": [failure]})
        add("backup_failed")
        side.wait(f"送不出去 {failure}", "(SELECT count(*) = 0 FROM messaging_outbox WHERE status = 'pending' AND attempts = 0 AND error = '')")
    for attempts in range(1, 6):
        side.control(fail={"sendMessage": [[502, "Bad Gateway", None]]})
        add("test", attempts=attempts)
        side.wait(f"第 {attempts + 1} 次失敗", "(SELECT count(*) = 0 FROM messaging_outbox WHERE status = 'pending' AND error = '')")
    side.steps.append(("之後多久再送", sql(side.database, "SELECT " + later).strip()))
    side.set("DELETE FROM messaging_outbox")
    add("backup_failed", "rt-editor")
    add("backup_failed", chat=1234)
    add("test", "rt-editor")
    add("disk_low", count=45)
    side.wait("一次很多則")
    # 同一個交易，服務才不會在中間先處理一半。
    side.set("""UPDATE users_user SET role = 'editor' WHERE username = 'rt-admin2';
        DELETE FROM messaging_telegramlink WHERE user_id = (SELECT id FROM users_user WHERE username = 'rt-admin2');
        INSERT INTO messaging_telegramlink (user_id, telegram_user_id, chat_id, display_name, username, bot_username, linked_at, uploads_to, awaiting, uploads_count)
            SELECT id, 5009, 5009, 'TG', '', 'bot_one', now(), 'album', '', 0 FROM users_user WHERE username = 'rt-admin2';
        INSERT INTO messaging_outbox (user_id, chat_id, event, summary, text, status, attempts, next_attempt_at, error, created_at)
            SELECT id, 5009, 'backup_failed', '不會送出', '不會送出', 'pending', 0, now(), '', now() FROM users_user WHERE username = 'rt-admin2'""")
    side.wait("不再是管理員", "NOT EXISTS (SELECT 1 FROM messaging_telegramlink WHERE telegram_user_id = 5009)")
    side.set("UPDATE users_user SET role = 'admin' WHERE username = 'rt-admin2'")
    side.control(fail={"getUpdates": [[500, "Oops", None]]})
    side.wait("暫時收不到", "(SELECT bot_status = 'error' AND last_error = 'Oops' FROM messaging_messengerstate)")
    side.wait("又收得到", "(SELECT bot_status = 'ok' AND last_error = '' FROM messaging_messengerstate)")


def checking(side):
    """服務啟動時會做一次定期的檢查和清理。"""
    clean = "(SELECT seen_at > now() - interval '3 seconds' AND bot_status = 'ok' FROM messaging_messengerstate)"
    side.set("DELETE FROM messaging_alertstate")
    side.set("DELETE FROM messaging_outbox")
    side.set("""INSERT INTO messaging_outbox (chat_id, event, summary, text, status, attempts, next_attempt_at, error, created_at) VALUES
        (1, 'reply', '舊的', '舊的', 'sent', 0, now(), '', now() - interval '31 days'), (1, 'reply', '新的', '新的', 'sent', 0, now(), '', now() - interval '29 days')""")
    side.set("UPDATE messaging_linkcode SET expires_at = now() - interval '2 days' WHERE used_at IS NOT NULL")
    side.set("UPDATE comments_comment SET deleted_at = now() - interval '2 days' WHERE deleted_at IS NOT NULL")
    side.set("INSERT INTO messaging_alertstate (key, active, count, window_start) VALUES ('comments:new', false, 8, now() - interval '11 minutes')")
    states = (("disk_free_bytes = 3000000000, worker_seen_at = now() - interval '5 minutes'", "enabled = true, every = 'day', last_ok_at = now() - interval '9 days'"),
              ("disk_free_bytes = 5000000000000, worker_seen_at = now()", "last_ok_at = now()"),
              ("disk_free_bytes = NULL, worker_seen_at = NULL", "enabled = false"))
    for number, (state, schedule) in enumerate(states):
        side.stop()
        side.set(f"UPDATE backups_backupstate SET {state}")
        side.set(f"UPDATE backups_backupschedule SET {schedule}")
        side.set("UPDATE messaging_messengerstate SET seen_at = NULL, bot_status = ''")
        side.start()
        side.wait(f"定期檢查 {number}", clean)
    # 換 token：無效的、無法解開的、沒有的。
    for change in ("token_encrypted = 'x'", "token_encrypted = ''"):
        side.stop()
        side.set(f"UPDATE messaging_telegramconfig SET {change}")
        side.set("UPDATE messaging_messengerstate SET bot_status = ''")
        side.start()
        side.wait(change, "(SELECT bot_status IN ('missing', 'undecryptable') FROM messaging_messengerstate)")
        side.do("GET", "/api/admin/messaging/")
    side.stop()


PARTS = {"photos": [linking, albums, notebooks], "service": [linking, commenting, sending, checking]}
_, _, wrong = both(Service, *PARTS[os.environ["PAIR"]])
sys.exit(bool(wrong))
