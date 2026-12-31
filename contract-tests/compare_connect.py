"""AI 工具的連線：同意頁、權杖、MCP 工具、連線管理。執行：contract-tests/connect.sh"""
import base64
import hashlib
import hmac
import html
import json
import re
import struct
import sys
import time
import traceback
import urllib.parse

from browser import Browser
from compare_media import Media
from pair import WORD, ZERO, both, sql

L, MCP, HOST = "/api/linkbooks/", "/api/connect/mcp", "http://localhost:18080"
AUTHORIZE, TOKEN, REVOKE, BACK = "/identity/o/authorize", "/identity/o/api/token", "/identity/o/api/revoke", "http://localhost:47123/callback"
VERIFIER = "v" * 50
CHALLENGE = base64.urlsafe_b64encode(hashlib.sha256(VERIFIER.encode()).digest()).rstrip(b"=").decode()
FORM = {"Content-Type": "application/x-www-form-urlencoded"}
SEEN = ["Cache-Control", "Pragma", "WWW-Authenticate", "X-Frame-Options", "Retry-After"]


class Connect(Media):
    # 哪一個同意頁、哪一個工具；網頁剪藏（compare_clipper.py）換成自己的。
    at, client, back, scope, target = AUTHORIZE, "claude-code", BACK, "connect", HOST + MCP

    def __init__(self, base):
        super().__init__(base)
        self.who, self.count = "rt-admin", 0
        self.people["訪客"] = Browser(base, "192.0.2.60")

    def plain(self, text):
        text = re.sub(r'("hash": ?")[0-9a-f]{64}', r"\1HASH", text)
        text = re.sub(r'("grant_id": ?")[0-9a-f]{32}', r"\1GRANT", text)
        text = re.sub(r'("(?:access|refresh)_token": ?")[\w-]{86}"', r'\1TOKEN"', text)
        text = re.sub(r"([?&#]code=)\w{30}\b", r"\1CODE", text)
        text = re.sub(r"csrfmiddlewaretoken=\w+", "csrfmiddlewaretoken=TOKEN", text)
        text = re.sub(r'(csrfmiddlewaretoken" value=|name="request" value=)"[^"]+"', r'\1"TOKEN"', text)
        # 每邊各自產生的驗證器密鑰。
        text = re.sub(r'("secret": ?)"gAAAA[^"]+"', r'\1"SECRET"', text)
        # 勾選的書在 Django 沒有指定順序；換成編號之後再排，兩邊才會相同。
        return re.sub(r'data-books="([^"]*)"', lambda m: f'data-books="{" ".join(sorted(m[1].split()))}"', super().plain(text))

    def note(self, name, answer):
        """連線裡的書在 Django 沒有指定順序，所以排好再比。"""
        if "/connections/" in name and answer.raw[:1] == b"{":
            body = json.loads(answer.raw)
            for row in body.get("connections", []):
                row.get("books", []).sort(key=lambda book: book["title"])
            answer.text = json.dumps(body, ensure_ascii=False)
            answer.raw = answer.text.encode()
        return super().note(name, answer)

    def spread(self):
        """每次換一個位址，才不會先碰到次數限制。"""
        self.count += 1
        return f"198.51.{self.count // 200}.{self.count % 200 + 1}"

    def show(self, name, answer):
        """網頁和 OAuth 的回應：狀態、去哪裡、重要的標頭、內容。"""
        body = answer.text if answer.status not in (301, 302) else ""
        if (answer.headers.get("Content-Type") or "").startswith("application/json") and answer.raw:
            body = json.dumps(json.loads(answer.raw), ensure_ascii=False)
        elif answer.status in (400, 403, 404, 405) and ('lang="zh' not in body or "表單驗證失敗" in body):
            body = "ERROR PAGE" if body else ""
        body = re.sub(r"\s+", " ", re.sub(r">\s+<", "><", body)).strip()
        headers = {key: answer.headers.get(key) for key in SEEN}
        if "?x=1" in name:  # 錯誤的回應多了 no-store，比 Django 版嚴格
            headers.update({"Cache-Control": None, "Pragma": None})
        # 拒絕的網頁 Rust 版一律不讓瀏覽器保存，比 Django 版嚴格。
        if answer.status in (403, 404) and body[:1] != "{":
            headers.update({"Cache-Control": None, "X-Frame-Options": None})
        if answer.status == 405:
            headers["Allow"] = answer.headers.get("Allow")
        self.steps.append((f"{self.who} {self.plain(name)[:300]}", self.plain(f"{answer.status} {answer.location or ''} {headers} {body}")))
        return answer

    # ---- 登入
    def asked(self, extra="", **changes):
        values = {"response_type": "code", "client_id": self.client, "redirect_uri": self.back, "scope": self.scope, "state": "s1",
                  "code_challenge": CHALLENGE, "code_challenge_method": "S256", "resource": self.target, **changes}
        return f"{self.at}?{urllib.parse.urlencode({key: value for key, value in values.items() if value is not None})}{extra}"

    def page(self, extra="", method="GET", **changes):
        path = self.asked(extra, **changes)
        return self.show(f"{method} {path}", self.people[self.who].ask(method, path))

    def send(self, fields, path=None, csrf=True):
        browser = self.people[self.who]
        browser.address = self.spread()
        token = [("csrfmiddlewaretoken", browser.cookies.get("csrftoken", ""))] if csrf else []
        return self.show(f"送出 {fields}", browser.ask("POST", path or self.at, urllib.parse.urlencode(token + [*fields.items()], doseq=True), FORM))

    def consent(self, ask=None, **fields):
        page = self.page(**(ask or {}))
        found = re.search(r'name="request" value="([^"]+)"', page.text)
        values = {"request": html.unescape(found[1]) if found else "", "scopes": "connect", "connection": "", "name": "筆電", "books": [self.book], "default_book": self.book, "days": 90,
                  "password": WORD, "action": "grant", **fields}
        return self.send({key: value for key, value in values.items() if value is not None})

    def post(self, path, method="POST", **fields):
        return self.show(f"{method} {path} {fields}", Browser(self.base, self.spread()).ask(method, path, urllib.parse.urlencode(fields, doseq=True), FORM))

    def exchange(self, code, path=TOKEN, **changes):
        fields = {"grant_type": "authorization_code", "client_id": self.client, "code": code, "redirect_uri": self.back, "code_verifier": VERIFIER,
                  "resource": self.target, **changes}
        # 授權碼不能出現在步驟名稱裡。
        answer = Browser(self.base, self.spread()).ask("POST", path, urllib.parse.urlencode({k: v for k, v in fields.items() if v is not None}, doseq=True), FORM)
        self.show(f"換權杖 {path} {changes}", answer)
        return json.loads(answer.raw or b"{}")

    def refresh(self, tokens, **changes):
        fields = {"grant_type": "refresh_token", "client_id": self.client, "refresh_token": tokens.get("refresh_token", ""), **changes}
        answer = Browser(self.base, self.spread()).ask("POST", TOKEN, urllib.parse.urlencode({k: v for k, v in fields.items() if v is not None}), FORM)
        self.show(f"更新權杖 {changes}", answer)
        return json.loads(answer.raw or b"{}")

    def code(self, ask=None, **fields):
        answer = self.consent(ask, **fields)
        found = re.search(r"[?&]code=(\w+)", answer.location or "")
        assert found, (self.base, answer.status, answer.location, re.findall(r'errorlist.*?</ul>', answer.text))
        return found[1]

    def connect(self, **fields):
        return self.exchange(self.code(**fields))

    # ---- 呼叫
    def raw(self, tokens, body, method="POST", path=MCP, kind="Bearer ", host=None):
        headers = {"Content-Type": "application/json", **({"Host": host} if host else {})}
        if tokens is not None:
            headers["Authorization"] = kind + tokens.get("access_token", "")
        return self.show(f"{method} {path} {body}", Browser(self.base, "192.0.2.70").ask(method, path, body, headers))

    def rpc(self, tokens, method, params=None):
        return self.raw(tokens, json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}))

    def tool(self, tokens, name, **arguments):
        self.rpc(tokens, "tools/call", {"name": name, "arguments": arguments})

    def register(self, tokens, url="https://claude.ai/artifact/JJZwu85foKMkyggSd5FtSe1", title="報告", **more):
        self.tool(tokens, "register_link", url=url, title=title, **more)

    def tools(self):
        return {row["name"]: row["id"] for row in self.do("GET", L + "connections/")["connections"]}


def asking(side):
    """誰可以看到同意頁，以及工具的要求哪裡不對。"""
    side.set("INSERT INTO linkbooks_linksettings (id, enabled) VALUES (1, true) ON CONFLICT (id) DO UPDATE SET enabled = true")
    side.set("DELETE FROM allauth_idp_oidc_token")
    for who in ("訪客", "rt-viewer", "rt-editor"):
        side.who = who
        side.page()
        side.do("GET", L + "connections/")
    side.who = "rt-admin"
    side.set("CREATE TABLE kept AS SELECT id FROM documents_document WHERE presentation = 'links' AND NOT is_trashed")
    side.set("UPDATE documents_document SET is_trashed = true WHERE id IN (SELECT id FROM kept)")
    side.page()
    side.set("UPDATE documents_document SET is_trashed = false WHERE id IN (SELECT id FROM kept)")
    side.set("DROP TABLE kept")
    side.page()
    side.set("UPDATE linkbooks_linksettings SET enabled = false")
    side.page()
    side.do("GET", L + "connections/")
    side.set("UPDATE linkbooks_linksettings SET enabled = true")
    side.set("INSERT INTO documents_sitesettings (id, site_name, notice, require_admin_mfa) VALUES (1, 'x', '{}', true) ON CONFLICT (id) DO UPDATE SET require_admin_mfa = true") if not sql(side.database, "SELECT 1 FROM documents_sitesettings").strip() else side.set("UPDATE documents_sitesettings SET require_admin_mfa = true")
    side.page()
    side.do("GET", L + "connections/")
    side.set("UPDATE documents_sitesettings SET require_admin_mfa = false")
    for changes in ({"code_challenge": None}, {"code_challenge": ""}, {"code_challenge": "", "code_challenge_method": None}, {"code_challenge_method": "plain"}, {"code_challenge_method": None}, {"code_challenge": None, "code_challenge_method": None},
                    {"scope": "openid"}, {"scope": ""}, {"scope": None}, {"scope": "connect connect"}, {"scope": "connect  x"}, {"scope": " connect "}, {"response_type": "token"}, {"response_type": None}, {"response_type": ""},
                    {"response_type": "x"}, {"response_type": "none"}, {"response_type": "code token"}, {"response_type": "id_token"}, {"state": None, "scope": "x"}, {"state": "", "scope": "x"}, {"state": "a b*~é&=", "scope": "x"}, {"state": None},
                    {"redirect_uri": "http://127.0.0.1:47123/callback"}, {"redirect_uri": "http://127.0.0.1:47124/callback"}, {"redirect_uri": None}, {"redirect_uri": BACK + "?x=1"}, {"redirect_uri": ""},
                    {"client_id": "codex"}, {"client_id": None}, {"client_id": "claude\0code"}, {"prompt": "none"}, {"prompt": "login"}, {"prompt": "login consent"}, {"prompt": "consent"}, {"prompt": "login none"}, {"prompt": ""}, {"prompt": "login", "state": "a b*~é"},
                    {"resource": "https://evil.example/mcp"}, {"resource": None}, {"resource": ""}, {"scope": "x", "response_mode": "fragment"}, {"response_mode": "query"}, {"nonce": "x", "其他": "<b>"}):
        side.page(**changes)
    for extra in ("&state=x", "&client_id=claude-code", "&scope=connect", "&response_type=code", "&redirect_uri=x", "&code_challenge=x", f"&resource={HOST}{MCP}", "&resource=x", "&prompt=login"):
        side.page(extra)
    for method in ("HEAD", "PUT", "DELETE", "PATCH", "OPTIONS"):
        side.page(method=method)
    for path in ("/.well-known/oauth-protected-resource/api/connect/mcp", "/.well-known/oauth-authorization-server"):
        for method in ("GET", "HEAD", "POST"):
            side.show(f"{method} {path}", Browser(side.base).ask(method, path))
    for path in ("/identity/o/device", "/identity/o/logout", "/identity/o/api/clients", "/identity/o/api/userinfo", "/.well-known/openid-configuration", "/.well-known/jwks.json"):
        side.show(path, Browser(side.base).get(path))


def allowing(side):
    side.who = "rt-admin"
    side.book, side.second = (side.do("POST", L, {"title": title})["id"] for title in ("規格連結", "工具 <b>連結</b>"))
    side.page()
    # 表單的錯誤。
    for fields in ({"password": "wrong"}, {"password": ""}, {"password": None}, {"name": " "}, {"name": "x" * 41}, {"name": "a\0b"}, {"name": "<b>\"'"}, {"books": []}, {"books": ["x"]}, {"books": [ZERO]}, {"books": [side.book, "x", ZERO]},
                   {"default_book": side.second}, {"default_book": ""}, {"default_book": ZERO}, {"default_book": "x"}, {"default_book": None}, {"books": [side.second], "default_book": side.second, "password": "x", "name": "新筆電", "days": 365},
                   {"days": 9999}, {"days": ""}, {"days": "x"}, {"days": None}, {"connection": ZERO}, {"connection": "x"}, {"connection": None, "password": "x"}, {"scopes": None}, {"scopes": "x"}, {"scopes": ["connect", "connect"], "password": "x"}, {"otp": "x" * 21},
                   {"password": "x" * 513}, {"name": None}, {"books": [], "default_book": "", "days": "", "name": "x" * 50, "password": "\0"},
                   {"request": None}, {"request": ""}, {"request": "x"}, {"request": "a:b:c"}, {"action": "deny"}, {"action": None}, {"action": ""}, {"action": "x"}):
        side.consent(**fields)
    side.send({"request": "x"}, csrf=False)
    side.send({"a": "b c", "action": "grant"}, csrf=False)
    side.consent({"state": None}, action="deny")
    side.consent({"state": "a b*~é"}, action="deny")
    side.do("GET", L + "connections/")
    # 授權碼。
    code = side.code(days=30, books=[side.book, side.second], default_book=side.second)
    for changes in ({"code_verifier": None}, {"code_verifier": ""}, {"code_verifier": "x" * 50}, {"redirect_uri": None}, {"redirect_uri": "http://127.0.0.1:47123/callback"}, {"client_id": None}, {"client_id": "x"}, {"client_secret": "x"},
                    {"client_secret": ""}, ):
        if changes != {"client_secret": ""}:
            side.exchange(code, **changes)
    side.exchange(code, state="s2", code_verifier=None)
    side.exchange(code, path=TOKEN + "?x=1")
    side.exchange(code, resource="https://evil.example/")
    side.exchange(code, grant_type="password")
    side.exchange(code, grant_type=None)
    side.exchange("x")
    side.exchange("")
    side.first = side.exchange(code)
    side.rpc(side.first, "ping")
    side.exchange(code)
    side.exchange(code)
    side.rpc(side.first, "ping")
    side.refresh(side.first)
    side.do("GET", L + "connections/")
    side.consent(name="筆電")
    side.consent(name=" 筆電 ", books=[side.second], default_book=side.second)
    side.exchange(side.code({"resource": None, "state": None, "redirect_uri": "http://127.0.0.1:47123/callback"}, name="沒有 resource"), resource=None, redirect_uri="http://127.0.0.1:47123/callback")
    side.exchange(side.code({"code_challenge": "", "code_challenge_method": "S256"}, name="沒有 challenge"))
    # 更新權杖。
    tokens = side.connect(connection=side.tools()["筆電"], name="", days=365)
    fresh = side.refresh(tokens)
    side.refresh(tokens)
    for changes in ({"resource": "https://evil.example/"}, {"grant_type": "x"}, {"grant_type": ""}, {"scope": "openid"}, {"client_id": "x"}, {"client_id": None}, {"refresh_token": fresh["access_token"]}):
        side.refresh(fresh, **{**changes, "refresh_token": changes.get("refresh_token", fresh["refresh_token"])}) if "refresh_token" not in changes else None
    fresh = side.refresh(fresh, resource=HOST + MCP, scope="connect")
    side.rpc(fresh, "ping")
    side.rpc(tokens, "ping")
    side.rpc({"access_token": fresh["refresh_token"]}, "ping")
    # 撤銷。
    for path, fields in ((REVOKE, {}), (REVOKE, {"token": ""}), (REVOKE, {"token": "x"}), (REVOKE, {"token": "x", "client_id": "claude-code"}), (REVOKE + "?a=1", {"token": "x", "client_id": "claude-code"}), (REVOKE, {"token": "x", "client_id": "claude-code", "client_secret": "x"})):
        side.post(path, **fields)
    for path in (TOKEN, REVOKE):
        for method in ("GET", "PUT", "HEAD", "OPTIONS"):
            side.post(path, method=method)

    def revoke(token, **more):
        body = urllib.parse.urlencode({"client_id": "claude-code", "token": token, **more})
        side.show(f"撤銷 {more}", Browser(side.base, side.spread()).ask("POST", REVOKE, body, FORM))
    revoke(fresh["refresh_token"], token_type_hint="access_token")
    revoke(fresh["access_token"])
    side.rpc(fresh, "ping")
    fresh = side.refresh(fresh)
    revoke(fresh["refresh_token"], token_type_hint="refresh_token")
    side.rpc(fresh, "ping")
    side.refresh(fresh)
    side.do("GET", L + "connections/")
    # 滿十個，以及不是自己的。
    side.set("""INSERT INTO linkbooks_linkconnection (id, user_id, client, name, grant_id, expires_at, created_at)
                SELECT md5('k' || n)::uuid, (SELECT id FROM users_user WHERE username = CASE WHEN n = 1 THEN 'rt-admin2' ELSE 'rt-admin' END), CASE WHEN n = 2 THEN 'codex' ELSE 'claude-code' END, '第 ' || n, '', '2026-01-01', '2026-01-01'::timestamptz + n * interval '1 hour'
                FROM generate_series(1, 8) n""")
    for n in (1, 2, 3):
        side.consent(connection=hashlib.md5(f"k{n}".encode()).hexdigest()[:8] + "-" + "-".join(hashlib.md5(f"k{n}".encode()).hexdigest()[a:b] for a, b in ((8, 12), (12, 16), (16, 20), (20, 32))))
    side.consent(name="第十一")
    side.set("DELETE FROM linkbooks_linkconnection_books WHERE linkconnection_id IN (SELECT id FROM linkbooks_linkconnection WHERE name LIKE '第 %' OR name LIKE '沒有 %')")
    side.set("DELETE FROM linkbooks_linkconnection WHERE name LIKE '第 %' OR name LIKE '沒有 %'")


def starting(side):
    """第二部分的準備：兩本書、一個連線、一個有雙因素驗證的管理員。"""
    side.who = "rt-admin"
    side.set("INSERT INTO linkbooks_linksettings (id, enabled) VALUES (1, true) ON CONFLICT (id) DO UPDATE SET enabled = true")
    side.set("DELETE FROM allauth_idp_oidc_token")
    side.book, side.second = (side.do("POST", L, {"title": title})["id"] for title in ("規格連結", "工具 <b>連結</b>"))
    side.connect()
    second = Browser(side.base, "192.0.2.80")
    second.get("/accounts/login/")
    assert second.form("/accounts/login/", login="rt-admin2@example.com", password=WORD).status == 302
    side.people["rt-admin2"] = second
    page = second.get("/accounts/2fa/totp/activate/")
    if page.status == 302:
        second.form(page.location, password=WORD)
        page = second.get("/accounts/2fa/totp/activate/")
    secret = re.search(r'data-copy="([A-Z2-7]{32})"', page.text)[1]

    def code(ahead=0):
        if time.time() % 30 > 24:
            time.sleep(6.5)
        digest = hmac.new(base64.b32decode(secret), struct.pack(">Q", int(time.time()) // 30 + ahead), hashlib.sha1).digest()
        at = digest[-1] & 15
        return f"{(struct.unpack('>I', digest[at:at + 4])[0] & 0x7fffffff) % 10**6:06}"
    done = second.form("/accounts/2fa/totp/activate/", code=code())
    assert done.status in (200, 302), re.findall(r'errorlist.*?</ul>', done.text)
    side.code_now = code


def using(side):
    side.who = "rt-admin"
    tokens = side.connect(connection=side.tools()["筆電"], books=[side.book], default_book=side.book)
    for method, params in (("initialize", {"protocolVersion": "2025-06-18"}), ("initialize", {"protocolVersion": "1999-01-01"}), ("initialize", {"protocolVersion": 5}), ("initialize", {}), ("ping", {}), ("tools/list", {}), ("x", {}), ("tools/call", {}), ("tools/call", {"name": "x"}),
                           ("tools/call", {"name": 5}), ("tools/call", {"name": "list_books", "arguments": [1]}), ("tools/call", {"name": "list_books", "arguments": []}), ("tools/call", {"name": "list_books", "arguments": None}), ("tools/call", {"name": "list_books", "arguments": "x"}), ("tools/call", {"name": "list_books"})):
        side.rpc(tokens, method, params)
    for body in ("{", "", "[]", '"x"', "5", "null", '{"id": 1}', '{"id": 1, "method": 5}', '{"id": 1, "method": "ping", "params": []}', '{"id": 1, "method": "ping", "params": null}', '{"method": "ping"}', '{"method": "x", "params": {}}', '{"id": null, "method": "ping"}', '{"id": {"a": [1.5]}, "method": "ping"}',
                 '[{"id": 1, "method": "ping"}]', '{"id": "é", "method": "nope"}'):
        side.raw(tokens, body)
    ping = '{"id": 1, "method": "ping"}'
    for method in ("GET", "PUT", "DELETE", "HEAD", "OPTIONS"):
        side.raw(tokens, "", method)
        side.raw(None, "", method)
    side.raw(tokens, ping, kind="Basic ")
    side.raw(tokens, ping, kind="bearer ")
    side.raw(tokens, ping, kind="Bearer  ")
    side.raw(tokens, ping, kind="")
    side.raw({}, ping)
    side.raw(tokens, ping, host="127.0.0.1:18080")
    side.show("瀏覽器的登入", side.people["rt-admin"].json("POST", MCP, ping))
    for path in ("/api/documents/", L, "/api/categories/"):
        side.raw(tokens, "", "GET", path)
    # 登記。
    register, url = lambda *a, **k: side.register(tokens, *a, **k), "https://claude.ai/artifact/JJZwu85foKMkyggSd5FtSe1"
    register(purpose=" 給自己  看 ")
    register(url + "#part", "報告 2", purpose="給大家看", book="沒有的")
    register(title="報告 2")
    item = side.do("GET", f"{L}{side.book}/")["items"][0]
    side.do("PATCH", f"{L}items/{item['id']}/", {"title": "我的標題", "revision": item["revision"], "status": "old"})
    for title in ("報告 2", "我的標題", "報告 3"):
        register(title=title, purpose="乙")
    for arguments in ({}, {"url": "javascript:alert(1)", "title": "x"}, {"url": "http://u:p@x.com", "title": "x"}, {"url": "https://x.com", "title": " "}, {"url": "https://x.com", "title": "a" * 241}, {"url": "", "title": ""}, {"url": None, "title": None, "purpose": None}, {"url": 5, "title": True, "purpose": [], "book": {}, "group": 1.5},
                      {"url": "https://x.com", "title": "x", "purpose": "x" * 301, "book": "x" * 241, "group": "x" * 41}, {"url": "https://x.com", "title": "x", "book": side.second}, {"url": "https://x.com", "title": "x", "book": "工具 <b>連結</b>"}, {"url": "a\0", "title": "\0"}, {"url": "https://x.com", "title": "x", "多的": 1, "group": "沒有的"}):
        side.tool(tokens, "register_link", **arguments)
    side.do("POST", f"{L}{side.book}/items/", {"url": "https://g.com", "title": "有分組", "group": "Work 工作"})
    register("https://h.com", "放進分組", group=" work 工作 ", book=side.book.upper())
    register("https://h2.com", "放進分組", group="WORK 工作", book=" 規格連結 ")
    # 新的分組自動新增；還沒有分組的再登記一次會放進去，已經有的不移動。
    register("https://n.com", "新分組", group=" 新的  Group ")
    register("https://n2.com", "新分組", group="新的 GROUP")
    register("https://n3.com", " ", group="留下的")
    register("https://n4.com", "後來才分組")
    for group in ("", "第二組", "第三組", "第二組", "x" * 41):
        register("https://n4.com", "後來才分組", group=group)
    register("https://n5.com", "後來才分組")
    register("https://n5.com", "改了標題", group="NEW 新的")
    register("https://n6.com", "後來才分組")
    register("https://n6.com", "後來才分組", group="work 工作")
    side.do("GET", f"{L}{side.book}/")
    register("https://g.com", "接手", purpose="它寫的")
    register("https://g.com", "再一次", purpose="它又寫")
    side.do("POST", f"{L}{side.second}/items/", {"url": "https://unticked.com", "title": "Secret"})
    register("https://unticked.com")
    side.tool(tokens, "list_books")
    # 時間。
    for n, at in enumerate(("2026-01-02T03:04:05Z", "2026-01-02T03:04:05+08:00", "2026-01-02T03:04:05", "2026-01-02", "20260102", "20260102T030405", "2026-01-02 03:04", "2026-1-2T3:04", "2026-01-02T03", "2026-01-02T0304", "2026-01-02T03:04:05,5+0800", "2026-01-02T03:04:05.1234567-06", "2026-01-02T03:04:05 +08:00", "2026-W01-5", "2026W015T03", "2026-W01",
                            "2099-01-01T00:00:00Z", "2026-03-08T02:30:00", "2026-11-01T01:30:00", "2026-01-02T24:00:00", "2026-02-30", "x", "", None, 5, True, [], "2026-01-02T03:04:05z", "2026-01-02T03:04:05+99:00", "2026-01-02T03:04:60Z", " 2026-01-02 ", "2026-01", "0001-01-01T00:00:00+08:00", "2026-01-02T03:04:05+08:00:30", "2026-01-02T03:04:05-00:00", "2026-1-2")):
        register(f"https://t{n}.com", f"時間 {n:02}", updated_at=at)
    side.times = sql(side.database, "SELECT title, content_updated_at FROM linkbooks_linkitem WHERE title LIKE '時間 %' AND content_updated_at < '2026-12-28' ORDER BY title")
    side.steps.append(("時間", side.times))
    # 時間相同的連結順序不固定，所以錯開。
    side.set("UPDATE linkbooks_linkitem SET content_updated_at = '2026-02-01'::timestamptz + right(title, 2)::int * interval '1 minute' WHERE title LIKE '時間 %'")
    side.do("GET", f"{L}{side.book}/")
    # 查詢、狀態、換網址。
    for arguments in ({}, {"query": "報告"}, {"query": "時間", "limit": 3}, {"query": "%"}, {"query": "secret"}, {"limit": 0}, {"limit": 51}, {"limit": "5"}, {"limit": "x"}, {"limit": None}, {"limit": 2.0}, {"limit": True}, {"query": "x" * 241}, {"query": 5}, {"query": None}):
        side.tool(tokens, "find_links", **arguments)
    for arguments in ({"url": url, "status": "broken"}, {"url": url, "status": "gone"}, {"url": url}, {}, {"url": "https://none.com", "status": "old"}, {"url": "x", "status": "old"}, {"url": "https://unticked.com", "status": "old"}, {"url": url, "status": "active"}, {"url": url, "status": None}, {"url": url, "status": ""}):
        side.tool(tokens, "set_link_status", **arguments)
    for old, new in ((url, "https://new.com"), (url, "https://new.com"), ("https://new.com", "https://g.com"), ("https://new.com", "https://unticked.com"), ("https://none.com", "https://z.com"), ("x", "y"), ("https://new.com", "ftp://x"), ("https://new.com", "https://new.com/#x"), ("https://unticked.com", "https://z.com"), ("", None)):
        side.tool(tokens, "replace_link", old_url=old, new_url=new)
    register(url)
    side.do("DELETE", f"{L}items/{item['id']}/")
    register("https://new.com")
    side.tool(tokens, "find_links", query="標題")
    # 另一個連線。
    other = side.connect(name="桌機", books=[side.second, side.book], default_book=side.second)
    side.register(other, "https://new.com")
    side.register(other, "https://g.com")
    side.register(other, "https://other.com", "SecretTitle")
    side.do("GET", f"{L}{side.second}/")
    register("https://other.com")
    side.tool(tokens, "find_links", query="Secret")
    side.do("POST", f"{L}{side.book}/items/", {"url": "https://more.com", "title": "x"})
    # 打不開的時候。
    side.set("UPDATE documents_sitesettings SET require_admin_mfa = true")
    side.tool(tokens, "list_books")
    register()
    side.set("UPDATE documents_sitesettings SET require_admin_mfa = false")
    side.set("UPDATE linkbooks_linksettings SET enabled = false")
    side.tool(tokens, "list_books")
    register()
    side.set("UPDATE linkbooks_linksettings SET enabled = true")
    side.set(f"UPDATE documents_document SET is_trashed = true WHERE id = '{side.second}'")
    side.register(other, "https://z.com", "x")
    side.register(other, "https://z.com", "x", book=side.second)
    side.register(other, "https://other.com", "x")
    side.tool(other, "list_books")
    side.do("GET", L + "connections/")
    side.set(f"UPDATE documents_document SET is_trashed = false WHERE id = '{side.second}'")
    side.tokens, side.other = tokens, other


def managing(side):
    side.who = "rt-admin"
    ids = side.tools()
    mine, other = (f"{L}connections/{ids[name]}/" for name in ("筆電", "桌機"))
    for body in ({}, {"name": " 新  名稱 "}, {"name": ""}, {"name": " "}, {"name": None}, {"name": "x" * 41}, {"name": "桌機"}, {"name": "筆電"}, {"books": [side.book, side.second]}, {"books": [side.book, side.second], "password": "wrong"}, {"books": [side.book, side.second], "password": WORD},
                 {"default_book": side.second}, {"books": [side.second]}, {"books": []}, {"books": [ZERO]}, {"books": ["x"]}, {"default_book": side.book}, {"default_book": ZERO}, {"default_book": "x"}, {"default_book": None}, {"books": None}, {"books": [side.book], "default_book": side.book}, {"books": [side.book], "default_book": side.book, "password": WORD}, {"code": "x" * 21}, "[]", "{"):
        side.do("PATCH", mine, body)
    # 在回收桶裡的書要留著。
    side.do("PATCH", mine, {"books": [side.book, side.second], "password": WORD})
    side.set(f"UPDATE documents_document SET is_trashed = true WHERE id = '{side.second}'")
    side.do("PATCH", mine, {"books": [side.book], "default_book": side.book})
    side.set(f"UPDATE documents_document SET is_trashed = false WHERE id = '{side.second}'")
    side.do("GET", L + "connections/")
    for path in (f"{L}connections/{ZERO}/", f"{L}connections/x/"):
        for method in ("PATCH", "DELETE", "GET"):
            side.do(method, path, {} if method == "PATCH" else None)
        side.do("POST", path + "stop/")
    side.do("GET", mine)
    # 把連結交給另一個連線。
    links = {row["title"]: row["id"] for row in side.do("GET", f"{L}{side.book}/")["items"]}
    side.do("PATCH", f"{L}items/{links['有分組']}/", {"connection": ids["桌機"]})
    side.register(side.tokens, "https://g.com")
    side.register(side.other, "https://g.com", "接手")
    side.do("PATCH", f"{L}items/{links['有分組']}/", {"connection": None})
    # 別的管理員，以及有雙因素驗證的人。
    side.who, code = "rt-admin2", side.code_now
    for method, path in (("GET", L + "connections/"), ("PATCH", mine), ("DELETE", mine), ("POST", mine + "stop/")):
        side.do(method, path, {"name": "x"} if method == "PATCH" else None)
    side.do("PATCH", f"{L}items/{links['有分組']}/", {"connection": ids["桌機"]})
    side.page(prompt="login")
    now = code()
    for otp in ("", "000000", "x", None):
        side.consent(otp=otp)
    answer = side.consent(otp=f" {now[:3]} {now[3:]} ")
    side.exchange(re.search(r"code=(\w+)", answer.location)[1])
    again = side.consent(otp=now, name="又一次")
    assert again.status == 200
    row = f"{L}connections/{side.tools()['筆電']}/"
    for body in ({"code": "000000"}, {"password": WORD}, {"code": now}, {"code": code(1)}):
        side.do("PATCH", row, {"books": [side.book, side.second], **body})
    # 停用、刪除、不再是管理員。
    side.who = "rt-admin"
    side.do("POST", mine + "stop/")
    side.do("POST", mine + "stop/")
    side.rpc(side.tokens, "ping")
    side.refresh(side.tokens)
    side.rpc(side.other, "ping")
    side.do("DELETE", other)
    side.rpc(side.other, "ping")
    side.do("DELETE", other)
    tokens = side.connect(connection=ids["筆電"])
    side.set("UPDATE linkbooks_linkconnection SET expires_at = now()")
    side.rpc(tokens, "ping")
    side.refresh(tokens)
    side.do("GET", L + "connections/")


def losing(side):
    """改成其他角色或停用之後，連線馬上不能用，恢復之後也一樣。"""
    side.who = "rt-admin2"
    one = side.do("GET", "/api/auth/me/").get("id") or sql(side.database, "SELECT id FROM users_user WHERE username = 'rt-admin'").strip()
    target = sql(side.database, "SELECT id FROM users_user WHERE username = 'rt-admin'").strip()
    del one
    for change, back in (({"role": "editor"}, {"role": "admin"}), ({"is_active": False}, {"is_active": True})):
        side.people["rt-admin"] = side.sign_in("rt-admin")
        side.who = "rt-admin"
        tokens = side.connect(connection=side.tools()["筆電"])
        side.rpc(tokens, "ping")
        side.who = "rt-admin2"
        side.do("PATCH", f"/api/admin/members/{target}/", change)
        side.rpc(tokens, "ping")
        side.do("PATCH", f"/api/admin/members/{target}/", back)
        side.rpc(tokens, "ping")
        side.refresh(tokens)


def limits(side):
    """次數限制。"""
    side.people["rt-admin"] = side.sign_in("rt-admin")
    side.who = "rt-admin"
    tokens = side.connect(name="算次數")
    # 次數依時鐘的每分鐘、每小時計算，所以不要跨過去。
    if time.time() % 60 > 30:
        time.sleep(61 - time.time() % 60)
    one = Browser(side.base, "192.0.2.90")
    answers = [one.ask("POST", TOKEN if n % 2 else REVOKE, "grant_type=refresh_token&refresh_token=x", FORM).status for n in range(62)]
    side.steps.append(("換權杖的次數", str(answers)))
    side.show("換太多次", one.ask("POST", TOKEN, "", FORM))
    browser = side.people["rt-admin"]
    browser.address = "192.0.2.91"
    answers = [browser.form(AUTHORIZE, action="x").status for _ in range(21)]
    side.steps.append(("同意頁的次數", str(answers)))
    side.show("送太多次", browser.form(AUTHORIZE, action="x"))
    many = Browser(side.base, "192.0.2.92")
    call = json.dumps({"id": 1, "method": "tools/call", "params": {"name": "set_link_status", "arguments": {}}})
    said = [many.ask("POST", MCP, call, {"Content-Type": "application/json", "Authorization": f"Bearer {tokens['access_token']}"}).raw for _ in range(122)]
    said = [json.loads(raw)["result"]["content"][0]["text"] for raw in said]
    side.steps.append(("寫入的次數", str([sum("太多次" in text for text in said), "太多次" in said[119], "太多次" in said[121]])))
    side.register(tokens)
    side.tool(tokens, "list_books")


def whole(scenario):
    """中途出錯時記下來，其他部分照樣比。"""
    def run(side):
        try:
            scenario(side)
        except Exception:
            side.broken = True
            print(side.folder, traceback.format_exc()[-900:])
    run.__name__ = scenario.__name__
    return run


if __name__ == "__main__":
    PARTS = {"1": (asking, allowing), "2": (starting, using, managing, losing, limits)}
    theirs, mine, wrong = both(Connect, *map(whole, PARTS[sys.argv[1]]))
    wrong += any(hasattr(side, "broken") for side in (theirs, mine))
    sys.exit(bool(wrong))
