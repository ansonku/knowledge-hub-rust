"""留言的操作。執行：contract-tests/comments.sh"""
import base64
import hashlib
import hmac
import json
import os
import random
import re
import subprocess
import sys
import time

from browser import Browser
from pair import HERE, RUST, ZERO, Side, both, sql

SECRET = os.environ["DJANGO_SECRET_KEY"]


def ticket(document, age=60, salt="comments.token", **changes):
    """自己簽一個代號，測試才不用等 3 秒；兩邊的格式相同，所以兩邊都要收。"""
    b64 = lambda raw: base64.urlsafe_b64encode(raw).decode().rstrip("=")  # noqa: E731
    digits, stamp, number = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz", "", int(time.time())
    while number:
        number, rest = divmod(number, 62)
        stamp = digits[rest] + stamp
    data = {"d": document, "n": b64(os.urandom(12)), "t": time.time() - age, **changes}
    value = f"{b64(json.dumps(data, separators=(',', ':')).encode())}:{stamp}"
    key = hashlib.sha256(f"{salt}signer{SECRET}".encode()).digest()
    return f"{value}:{b64(hmac.new(key, value.encode(), hashlib.sha256).digest())}"


class Comments(Side):
    def __init__(self, base):
        super().__init__(base)
        self.addresses = 0

    def plain(self, text):
        text = re.sub(r'"token_hash": "[0-9a-f]{64}"', '"token_hash": "HASH"', text)
        text = re.sub(r'"(undo|token)": "[^"]{16,}"', r'"\1": "RANDOM"', text)
        text = re.sub(r'"color": [1-5]', '"color": N', text)
        # 內容的雜湊值兩邊要完全相同。
        return re.sub(r'"text_hash": "([0-9a-f]{64})"', r'"text_hash": "\1"', super().plain(re.sub(r'("text_hash": ")([0-9a-f]{64})', lambda m: m[1] + "-".join(re.findall(".{16}", m[2])), text)))

    def note(self, name, answer):
        for cookie in answer.set_cookies:
            if cookie.startswith("hub_commenter="):
                name_and_rest = re.sub(r"=[\w-]{43};", "=TOKEN;", cookie)
                self.steps.append(("cookie", re.sub(r"expires=[^;]+", "expires=WHEN", name_and_rest)))
        return super().note(name, answer)

    def visitor(self, name, address=None):
        self.addresses += 1
        self.people[name] = Browser(self.base, address or f"198.51.{self.addresses // 250}.{1 + self.addresses % 250}")
        self.who = name

    def say(self, document, text="", name="路人", age=60, **more):
        body = {"text": text, "name": name, "token": ticket(document, age), **more}
        raw = json.dumps(body, ensure_ascii=False)
        path = f"/api/public/articles/{document}/comments/"
        shown = self.plain(json.dumps({**body, "token": "…"}, ensure_ascii=False))[:150]
        return self.note(f"留言 {shown!r}", self.people[self.who].json("POST", path, raw)).get("comment", {}).get("id")

    def tables(self):
        found = super().tables()
        rows = sql(self.database, "SELECT row_to_json(t) FROM messaging_outbox t WHERE event = 'comment_new'").strip().split("\n")
        found["通知"] = sorted(self.plain(re.sub(r'"id": ?\d+,', "", row)) for row in rows)
        return found

    def set(self, statement):
        sql(self.database, statement)

    def look(self, document, *who):
        for name in who or ("rt-admin", "rt-viewer", *[name for name in self.people if not name.startswith("rt-")][-3:]):
            self.who = name
            self.do("GET", f"/api/public/articles/{document}/comments/")

    def act(self, action, *ids):
        self.who = "rt-admin"
        return self.do("POST", "/api/admin/comments/actions/", {"action": action, "ids": list(ids)})

    def undo(self, code):
        self.who = "rt-admin"
        self.do("POST", "/api/admin/comments/undo/", {"undo": code})

    def visitor_of(self, comment):
        return int(sql(self.database, f"SELECT visitor_id FROM comments_comment WHERE id = '{comment}'"))


ADMIN = "/api/admin/comments/"


def prepare(side):
    """公開的文章、有連結 Telegram 的測試管理員。"""
    side.docs = sql(side.database, "SELECT p.document_id FROM documents_articlepublication p JOIN documents_document d ON d.id = p.document_id WHERE NOT d.is_trashed ORDER BY 1").split()
    side.set("""INSERT INTO messaging_telegramlink (telegram_user_id, chat_id, display_name, username, bot_username, linked_at, user_id, awaiting, uploads_count, uploads_to)
                SELECT 777, 777, 'x', 'x', 'x', now(), id, '', 0, 'album' FROM users_user WHERE username = 'rt-admin'""")
    side.set("UPDATE comments_commentsettings SET enabled = true, review = 'first', admin_name = 'name', per_10_minutes = 3, per_day = 20, pending_limit = 200")


def reading(side):
    private = sql(side.database, "SELECT id FROM documents_document WHERE id NOT IN (SELECT document_id FROM documents_articlepublication) ORDER BY 1 LIMIT 1").strip()
    side.visitor("訪客")
    for document in side.docs:
        side.look(document, "rt-admin", "rt-editor", "訪客")
    for query in ("?page=2", "?page=", "?page=0", "?page=1001", "?page=x", "?page=1.0", "?page=1&page=3"):
        side.do("GET", f"/api/public/articles/{side.docs[0]}/comments/{query}")
    for document in (private, ZERO, "x"):
        for path in ("comments/", "comments/token/"):
            side.do("GET", f"/api/public/articles/{document}/{path}")
            side.do("POST", f"/api/public/articles/{document}/{path}", {"text": "x"})
    side.do("DELETE", f"/api/public/articles/{side.docs[0]}/comments/")
    side.do("GET", f"/api/public/comments/{ZERO}/")
    for who in ("訪客", "rt-viewer", "rt-admin"):
        side.who = who
        side.do("DELETE", f"/api/public/comments/{ZERO}/")
        for path in ("", "?tab=approved", "?tab=trusted", "?tab=blocked", "?tab=x&page=x", "?tab=&page=2", "summary/", "settings/"):
            side.do("GET", ADMIN + path)
        for path in ("actions/", "undo/", "settings/", f"{ZERO}/reply/"):
            side.do("PUT" if path == "settings/" else "POST", ADMIN + path, {})
    side.do("POST", ADMIN, {})


def visiting(side):
    d = side.docs[0]
    at = f"/api/public/articles/{d}/comments/"
    side.visitor("甲")
    side.do("POST", at + "token/")
    side.do("POST", at + "token/", "{")
    # 真的拿一個代號來用：太快。
    fresh = json.loads(side.people["甲"].json("POST", at + "token/", "").raw)["token"]
    side.do("POST", at, {"text": "太快", "name": "甲", "token": fresh})
    for body in ("", "{", "[]", {}, {"text": None, "name": 5, "reply_to": "x", "token": [], "subject": {}}, {"text": "字" * 5001, "name": "x" * 201, "token": "x" * 501, "subject": "x" * 5001},
                 {"text": "x"}, {"text": "x", "token": "a:b:c"}, {"text": "x", "token": ticket(d, salt="other")}, {"text": "x", "token": ticket(side.docs[1])}, {"text": "x", "token": ticket(d, 7300)},
                 {"text": "x", "token": "剛拿到"}, {"text": "x", "token": ticket(d), "subject": "機器"}, {"text": "a\0b", "name": "x"}):
        # 代號要在送出的當下才做，否則電腦忙的時候會超過「太快」的 3 秒。
        if isinstance(body, dict) and body.get("token") == "剛拿到":
            body = {**body, "token": ticket(d, 0)}
        side.do("POST", at, body)
    answer = side.people["甲"].ask("POST", at, "text=x", {"Content-Type": "application/x-www-form-urlencoded"})
    side.note("表單", answer)
    side.visitor("甲")
    for text, name in ((" \n\u200b", "甲"), ("字" * 501, "甲"), ("你好", " "), ("你好", "很" * 21), ("你好", "ＡＤＭＩＮ"), ("你好", "測試 rt-viewer"), ("你好", "rt-editor"), ("你好", "r\u200bt-off"), ("你好", "站 長")):
        side.say(d, text, name)
    a = side.say(d, "第一則 <b>留言</b>\r\n\r\n\r\n\r\n完", " 小\t甲 ")
    side.say(d, "第一則 <b>留言</b>\n\n完", "小甲")  # 一樣的
    side.say(d, "看 example.com", "小甲", reply_to=a)  # 還沒公開，不能回覆
    side.look(d)
    side.visitor("乙")
    b = side.say(d, "看 example.com 和 www.b.tw", "乙")
    side.say(d, "https://a.tw https://b.tw https://c.tw", "乙")
    side.say(d, "第一則 <b>留言</b> 完" * 3, "乙")
    same = side.say(d, "第二則，內容夠長，換一個人寫也算重複的一則留言。", "乙")
    side.visitor("丙", "2001:db8:1:2::1")
    side.say(d, "第二則，內容夠長，換一個人寫也算重複的 一則留言。", "丙")
    side.say(d, "你好", "丙")
    side.people["丙"].address = "2001:db8:1:2:ffff::9"
    side.say(d, "你好2", "丙")
    side.say(d, "你好3", "丙")
    side.say(d, "你好4 太多了", "丙")
    side.people["丙"].address = "::ffff:192.0.2.77"
    side.say(d, "你好5", "丙")
    side.act("approve", a, a.upper())
    side.act("approve", a, b, ZERO)
    side.look(d)
    side.who = "丙"
    c = side.say(d, "回覆第一則", "丙", reply_to=a)
    side.who = "rt-admin"
    e = side.say(d, "管理員回覆", reply_to=a)
    side.who = "rt-viewer"
    f = side.say(d, "成員回覆管理員", reply_to=e)
    side.say(side.docs[1], "回覆別篇的", reply_to=e)
    side.say(d, "", reply_to=e)
    side.look(d)
    side.act("approve", c)
    # 網站名稱署名。
    side.who = "rt-admin"
    side.do("PUT", ADMIN + "settings/", {"admin_name": "site"})
    side.look(d)
    side.who = "rt-admin"
    for tab in ("pending", "approved", "trusted"):
        side.do("GET", f"{ADMIN}?tab={tab}")
    # 收回自己的。
    for who, comment in (("乙", a), ("rt-viewer", e), ("rt-admin", f), ("甲", a), ("甲", a), ("rt-admin", e), ("乙", same)):
        side.who = who
        side.do("DELETE", f"/api/public/comments/{comment}/")
    side.look(d)
    side.who = "rt-viewer"
    side.say(d, "回覆刪掉的", reply_to=e)
    for n in range(10):
        side.say(d, f"成員第 {n} 則")
    side.who = "rt-admin"
    side.do("GET", f"{ADMIN}?tab=approved")
    side.set("UPDATE messaging_notificationsettings SET include_own = true")
    side.set("UPDATE messaging_alertstate SET window_start = now() - interval '11 minutes' WHERE key = 'comments:new'")
    side.visitor("丁")
    side.say(d, "時間到了之後 & <的> \"第\" '一' 則" + "長" * 330, "丁<b>")
    side.set("UPDATE messaging_alertstate SET window_start = now() - interval '11 minutes', count = 3 WHERE key = 'comments:new'")
    side.who = "rt-admin"
    side.say(d, "管理員自己的也通知")


def reviewing(side):
    side.set("UPDATE comments_commentsettings SET per_10_minutes = 100, per_day = 1000")
    d = side.docs[2]
    ids = {}
    for n, name in enumerate("戊己庚辛壬癸"):
        side.visitor(name)
        ids[name] = [side.say(d, f"{name} 的第 {m} 則", name) for m in range(2)]
    people = {name: side.visitor_of(pk[0]) for name, pk in ids.items()}
    first = side.act("approve_trust", ids["戊"][0], ids["己"][0], ZERO)
    side.do("GET", ADMIN + "?tab=trusted")
    side.who = "戊"
    third = side.say(d, "已經信任了", "戊")
    side.say(d, "有網址仍要等 a.com", "戊")
    # 有人回覆的不能復原。
    side.who = "rt-viewer"
    side.set("UPDATE hub_security_cache SET cache_key = cache_key WHERE false")
    side.act("approve", ids["庚"][0])
    side.who = "rt-admin"
    side.say(d, "回覆", reply_to=ids["戊"][0])
    side.undo(first["undo"])
    side.undo(first["undo"])
    side.look(d, "rt-admin", "戊", "己")
    gone = side.act("delete_block", ids["庚"][0], ids["辛"][0], ids["辛"][0])
    for who in ("庚", "辛"):
        side.who = who
        side.say(d, "被封鎖了", who)
    side.who = "rt-admin"
    side.do("GET", ADMIN + "?tab=blocked")
    side.act("unblock", people["庚"])
    side.undo(gone["undo"])
    side.act("delete_block", ids["壬"][0])
    free = side.act("unblock", people["壬"], str(people["壬"]), 999999999)
    side.undo(free["undo"])
    trusted = side.act("approve_trust", ids["癸"][0])
    lost = side.act("untrust", people["癸"], people["戊"])
    side.undo(trusted["undo"])
    side.undo(lost["undo"])
    side.do("GET", ADMIN + "?tab=trusted")
    removed = side.act("delete", ids["癸"][0], third)
    side.act("delete", third)
    side.undo(removed["undo"])
    for body in ({"action": "x", "ids": []}, {"action": "approve", "ids": []}, {"action": "approve"}, {"ids": [ZERO]}, {"action": "approve", "ids": "x"}, {"action": "approve", "ids": ["x"]}, {"action": "approve", "ids": [None]},
                 {"action": "approve", "ids": [1]}, {"action": "untrust", "ids": [0]}, {"action": "untrust", "ids": ["1", "x"]}, {"action": "untrust", "ids": [True]}, {"action": "untrust", "ids": [ZERO]}, {"action": "untrust", "ids": [2.0]},
                 {"action": "delete", "ids": [ZERO] * 201}, {"action": "delete", "ids": [ZERO] * 200}, {"action": "untrust", "ids": [2**63 - 1]}, {"action": "untrust", "ids": [2**63]}, {"action": None, "ids": None}, "{"):
        side.do("POST", ADMIN + "actions/", body)
    for body in ({}, {"undo": ""}, {"undo": "x" * 65}, {"undo": "x"}):
        side.do("POST", ADMIN + "undo/", body)
    # 直接回覆等待中的留言。
    for name, body in (("己", {"text": " "}), ("己", {"text": "回你", "trust": True}), ("己", {"text": "再回一次"}), ("壬", {"text": "一起核准"}), ("壬", {"trust": "x"})):
        side.do("POST", f"{ADMIN}{ids[name][1]}/reply/", body)
    side.do("POST", f"{ADMIN}{ids['壬'][0]}/reply/", {"text": "已經刪除"})
    side.do("PUT", ADMIN + "settings/", {"review": "every"})
    side.act("approve_trust", ids["辛"][1])
    side.who = "己"
    side.say(d, "每則都要審核", "己")
    side.who = "rt-admin"
    side.do("PUT", ADMIN + "settings/", {"review": "none", "pending_limit": 10})
    side.who = "己"
    side.say(d, "不用審核", "己")
    side.look(d)
    side.set("UPDATE comments_comment SET status = 'pending', approved_at = NULL WHERE id IN (SELECT id FROM comments_comment WHERE visitor_id IS NOT NULL AND deleted_at IS NULL ORDER BY created_at, id LIMIT 12)")
    side.who = "己"
    side.say(d, "太多在等了", "己")
    # 文件的開關、回收桶、下架。
    side.set("UPDATE comments_commentsettings SET pending_limit = 5000")
    side.who = "rt-admin"
    switch = f"/api/documents/{d}/comments-enabled/"
    for body in ({"comments_enabled": False}, {"comments_enabled": False}, {}, {"comments_enabled": None}, {"comments_enabled": "x"}):
        side.do("PUT", switch, body)
    side.do("PUT", f"/api/documents/{ZERO}/comments-enabled/", {"comments_enabled": True})
    side.do("GET", switch)
    side.do("POST", f"{ADMIN}{ids['癸'][1]}/reply/", {"text": "關閉之後"})
    side.look(d)
    side.say(d, "關閉之後")
    side.do("POST", f"/api/public/articles/{d}/comments/token/")
    side.who = "rt-editor"
    side.do("PUT", switch, {"comments_enabled": True})
    side.who = "rt-admin"
    side.do("PUT", switch, {"comments_enabled": True})
    side.do("DELETE", f"/api/documents/{side.docs[0]}/")
    side.do("GET", ADMIN + "?tab=approved")
    side.do("GET", ADMIN + "summary/")
    side.look(side.docs[0])


def configuring(side):
    side.who = "rt-admin"
    at = ADMIN + "settings/"
    for body in ({}, {"enabled": None, "review": "x", "admin_name": "", "blocked_words": None, "per_10_minutes": 0, "per_day": 1001, "pending_limit": "x"}, {"per_10_minutes": None, "per_day": 5.5, "pending_limit": 9},
                 {"enabled": "x", "telegram_notify": "x"}, {"telegram_notify": "x"}, {"blocked_words": "賭場\n\n ＣＡＳＩＮＯ \ncasino\r\n\u200b\n發票 特價"}, {"blocked_words": "賭場\nＣＡＳＩＮＯ\n發票 特價"},
                 {"blocked_words": "字" * 51}, {"blocked_words": "\n".join(map(str, range(201)))}, {"blocked_words": "x" * 10401}, {"telegram_notify": False}, {"telegram_notify": False, "per_10_minutes": "5"},
                 {"per_10_minutes": 100, "per_day": 1000, "review": "none"}):
        side.do("PUT", at, body)
    d = side.docs[1]
    side.visitor("子")
    for text, name in (("去賭\u200b場玩", "子"), ("你好", "Casino 王"), ("發票特價", "子"), ("發票　特價", "子")):
        side.say(d, text, name)
    # 隨機的內容：清理、比對和網址的規則要完全相同。
    rng = random.Random(11)
    pieces = ["a", "B", "１", "Ａ", " ", "　", "\n", "\r\n", "\t", "\u200b", "\u202e", "\u3164", "é", "e\u0301", "ß", "İ", "ﬁ", "😀", "👨\u200d👩", "\u00ad", "\u0007", "\u2028", "\x1c", "。", "，", ",", "https://", "http://", "www.", "example", ".com", ".tw", "。com",
              ".text", "@", "/", "?q=1", "-", "_", ":80", "好", "漂亮", "カ\uff9e", "Σς", "\ufeff", "\u0600", "\ue000", "(", ")", "x.co", "ab.io/"]
    for n in range(130):
        if n % 25 == 0:
            side.visitor(f"隨機{n}")
        side.say(d, "".join(rng.choices(pieces, k=rng.randint(1, 14))), "".join(rng.choices(pieces, k=rng.randint(1, 5))))
    side.do("GET", f"/api/public/articles/{d}/comments/?page=2")
    side.do("GET", f"/api/public/articles/{d}/comments/?page=3")
    side.who = "rt-admin"
    for page in (1, 2, 3):
        side.do("GET", f"{ADMIN}?tab=approved&page={page}")
    side.do("PUT", at, {"enabled": False, "telegram_notify": True})
    side.look(d)
    side.say(d, "關掉之後")
    side.do("POST", f"/api/public/articles/{d}/comments/token/")
    side.do("GET", f"/api/public/articles/{d}/comments/?page=x")
    side.set("DELETE FROM comments_commentsettings")
    side.who = "rt-admin"
    side.do("GET", at)
    side.do("PUT", at, {"enabled": True})


def cleaning(side):
    """刪除滿一天的留言和很久沒來的訪客。"""
    side.set("""UPDATE comments_comment SET deleted_at = now() - interval '25 hours' WHERE deleted_at IS NOT NULL;
                UPDATE comments_comment SET deleted_at = now() - interval '25 hours' WHERE id IN (
                    SELECT id FROM (SELECT id, row_number() OVER (ORDER BY created_at, text_hash) AS n FROM comments_comment WHERE deleted_at IS NULL) t WHERE n % 3 = 0);
                UPDATE comments_comment SET deleted_at = now() - interval '23 hours' WHERE id IN (
                    SELECT id FROM (SELECT id, row_number() OVER (ORDER BY created_at, text_hash) AS n FROM comments_comment WHERE deleted_at IS NULL) t WHERE n % 5 = 0);
                UPDATE comments_visitor SET last_seen_at = now() - interval '91 days';
                INSERT INTO comments_blockedcount (hour, reason, count) VALUES (now() - interval '31 days', 'old', 4), (now() - interval '29 days', 'new', 4)""")
    if side.base == RUST:
        url = f"postgres://hub:{os.environ['POSTGRES_PASSWORD']}@127.0.0.1:15433/{side.database}"
        command = [os.environ["BINARY"], "clear-comments"]
        out = subprocess.run(command, env={**os.environ, "DATABASE_URL": url}, capture_output=True, text=True, check=True, cwd=HERE.parent).stdout
    else:
        command = ["docker", "exec", f"km-rust-{os.environ['PAIR']}-django", "python", "manage.py", "shell", "-c", "from comments.services import purge; print('清掉', purge(), '則')"]
        out = subprocess.run(command, capture_output=True, text=True, check=True).stdout
    side.steps.append(("清理", re.findall(r"清掉 (\d+) 則", out)[0]))
    side.set("UPDATE comments_commentsettings SET enabled = true")
    side.look(side.docs[1])
    side.look(side.docs[2])


theirs, mine, wrong = both(Comments, prepare, reading, visiting, reviewing, configuring, cleaning)
sys.exit(bool(wrong))
