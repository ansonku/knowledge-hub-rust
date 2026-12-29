"""Telegram 的設定頁和通知。執行：contract-tests/messaging.sh"""
import re
import sys

from bot import Bot
from browser import Browser
from pair import WORD, ZERO, both, sql

M = "/api/admin/messaging/"
ONE, TWO = "111222:" + "a" * 35, "222333:" + "b" * 35
ALERTS = "messaging_alertstate"


def settings(side):
    for who in ("rt-viewer", "rt-editor", "rt-admin"):
        side.who = who
        for method, path in (("GET", ""), ("POST", ""), ("PUT", "token/"), ("DELETE", "token/"), ("GET", "token/"), ("POST", "link/"), ("DELETE", "link/"),
                             ("GET", "link/1/"), ("GET", "link/x/"), ("GET", "link/99999999999999999999/"), ("PUT", "events/"), ("POST", "test/"), ("PUT", "uploads/")):
            side.do(method, M + path, None if method == "GET" else {})
    for token in ("x", "", None, "1" * 201, ONE + "!", f" {ONE} "):
        side.do("PUT", M + "token/", {"token": token})
    side.do("PUT", M + "token/", {"token": ONE, "password": "wrong"})
    for start in ("333", "401", "500", "600"):
        side.do("PUT", M + "token/", {"token": start + ONE[3:], "password": WORD})
    side.do("PUT", M + "token/", {"token": f" {ONE} ", "password": WORD})
    side.do("PUT", M + "token/", {"token": ONE, "password": WORD})
    for body in ({}, {"password": "x"}, {"password": WORD}, {"password": WORD}):
        code = side.do("POST", M + "link/", body).get("id")
        if code:
            side.do("GET", f"{M}link/{code}/")
    side.set("UPDATE messaging_linkcode SET expires_at = now()")
    side.do("GET", f"{M}link/{code}/")
    side.link("rt-admin", 5001)
    side.do("GET", f"{M}link/{code}/")
    side.set("UPDATE messaging_linkcode SET used_at = now(), used_by_telegram_id = 5001")
    side.do("GET", f"{M}link/{code}/")
    side.do("POST", M + "test/", {})
    for body in ({"events": {}, "include_own": False}, {"events": {"backup_done": True, "comment_new": "no"}, "include_own": True}, {"events": {"backup_done": "x", "disk_low": None}, "include_own": 3},
                 {"events": [], "include_own": True}, {"events": {"b": True, "a": True}, "include_own": True}, {"events": None}, {"events": {"backup_done": False}, "include_own": False}):
        side.do("PUT", M + "events/", body)
    album = sql(side.database, "SELECT id FROM documents_document WHERE presentation = 'gallery' AND format = 'md' AND NOT is_trashed ORDER BY id LIMIT 1").strip()
    plain = sql(side.database, "SELECT id FROM documents_document WHERE presentation = 'article' AND NOT is_trashed ORDER BY id LIMIT 1").strip()
    category = sql(side.database, "SELECT id FROM documents_category ORDER BY id LIMIT 1").strip()
    for enabled, one, where in ((True, album, category), (False, None, None), (True, plain, None), (True, ZERO, None), (True, None, ZERO), ("x", "x", "x"), (True, album, None)):
        side.do("PUT", M + "uploads/", {"enabled": enabled, "default_album": one, "new_album_category": where})
    # 換成別的 bot：綁定會解除。
    side.do("PUT", M + "token/", {"token": TWO, "password": WORD})
    side.link("rt-admin", 5001, "bot_two")
    side.do("DELETE", M + "token/", {"password": "x"})
    side.do("DELETE", M + "token/", {"password": WORD})
    side.do("DELETE", M + "token/", {"password": WORD})
    side.do("POST", M + "link/", {"password": WORD})
    side.do("PUT", M + "token/", {"token": TWO, "password": WORD})
    for seen in ("now()", "now() - interval '1 hour'"):
        for status in ("ok", "invalid", "error"):
            side.set(f"UPDATE messaging_messengerstate SET seen_at = {seen}, bot_status = '{status}', last_error = '出錯了', "
                     "ignored = jsonb_build_object(to_char(now() at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24'), 3, to_char((now() - interval '30 hours') at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24'), 5)")
            side.do("GET", M)
    side.do("DELETE", M + "link/", {})
    side.do("DELETE", M + "link/", {})


def happenings(side):
    """網站上發生的事要排出一樣的訊息。"""
    side.set("DELETE FROM messaging_outbox")
    side.set("DELETE FROM messaging_telegramlink")
    side.link("rt-admin", 5001)
    other = sql(side.database, "SELECT username FROM users_user WHERE role = 'admin' AND is_active AND username <> 'rt-admin' ORDER BY username LIMIT 1").strip()
    side.link(other, 5002)
    people = dict(row.split("|") for row in sql(side.database, "SELECT username, id FROM users_user").splitlines())
    category = side.do("POST", "/api/categories/", {"name": "通知 <b>&\"'"})["id"]
    for own in (False, True):
        for on in (True, False):
            keys = ("document_created", "publication_changed", "member_activated", "admin_added", "mfa_disabled", "login_failures")
            side.who = "rt-admin"
            side.do("PUT", M + "events/", {"events": {key: on for key in keys}, "include_own": own})
            for who in ("rt-admin", "rt-editor"):
                side.who = who
                side.do("POST", "/api/documents/new/", {"title": f"<新> & {who} {on} {own}", "category": category})
                made = side.send("/api/documents/", f"{who}{on}{own}.md", f"# 通知 {who} {on} {own}".encode())
                side.who = "rt-admin"
                at = f"/api/documents/{made['id']}/publication/"
                for _ in range(2):
                    side.do("POST", at, {"version": made["current_version"]["id"], "title": made["title"]})
                side.do("DELETE", at)
                side.do("POST", at, {"version": made["current_version"]["id"], "title": made["title"]})
                side.do("DELETE", f"/api/documents/{made['id']}/")
            # 角色、雙因素驗證：在會員管理頁操作。
            manager = side.people["rt-admin"]
            manager.get("/accounts/reauthenticate/")
            manager.form("/accounts/reauthenticate/", password=WORD)
            page = f"/accounts/manage/{people['rt-viewer']}/"
            side.set(f"UPDATE {ALERTS} SET notified_at = notified_at - interval '1 hour' WHERE key LIKE 'mfa:%'")
            side.set(f"INSERT INTO mfa_authenticator (user_id, type, data, created_at) VALUES ('{people['rt-viewer']}', 'totp', '{{}}', now())")
            for fields in ({"action": "role", "role": "admin"}, {"action": "role", "role": "admin"}, {"action": "role", "role": "viewer"},
                           {"action": "mfa", "reason": "測試", "verified": "on"}):
                answer = manager.form(page, **fields)
                side.steps.append((f"{fields}", f"{answer.status} {answer.location}"))
            name = f"new-{on}-{own}".lower()
            answer = manager.form("/accounts/manage/", username=name, email=f"{name}@example.com", role="editor", display_name=f"新人 {name}")
            side.steps.append((f"邀請 {name}", f"{answer.status} {answer.location}"))
            address = re.findall(r"http://localhost:18080(/accounts/activate/\S+)", side.letters())[-1]
            visitor = Browser(side.base, "192.0.2.98")
            visitor.get(address)
            page = "/accounts/activate/" + address.split("/")[3] + "/"
            visitor.get(page)
            answer = visitor.form(page, new_password1=WORD, new_password2=WORD)
            side.steps.append((f"啟用 {name}", f"{answer.status} {answer.location}"))
            side.set(f"DELETE FROM {ALERTS} WHERE key LIKE 'login%'")
            for number in range(6):
                browser = Browser(side.base, f"192.0.2.{50 + number + 10 * on + 20 * own}")
                browser.get("/accounts/login/")
                answer = browser.form("/accounts/login/", login="RT-Viewer@example.com" if number % 2 else "rt-viewer@example.com", password="錯的")
                side.steps.append((f"登入失敗 {number}", str(answer.status)))
    browser = Browser(side.base, "192.0.2.99")
    browser.get("/accounts/login/")
    browser.form("/accounts/login/", login="nobody@example.com", password="錯的")
    sent = dict(row.split("|") for row in sql(side.database, "SELECT event, count(*) FROM messaging_outbox GROUP BY 1").splitlines())
    if side.folder == "django":
        print("Django 排出的訊息：", sent)
    assert {"document_created", "publication_changed", "admin_added", "login_failures", "mfa_disabled", "member_activated"} <= sent.keys(), sent


_, _, wrong = both(Bot, settings, happenings)
sys.exit(bool(wrong))
