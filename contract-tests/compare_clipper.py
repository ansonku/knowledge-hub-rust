"""網頁剪藏：登入、收藏文章、管理連線。執行：contract-tests/clipper.sh"""
import html
import json
import re
import sys
import time

from browser import Browser
from compare_connect import FORM, HOST, MCP, REVOKE, TOKEN, Connect, whole  # noqa: F401
from compare_media import animation, describe, save, scene
from pair import FILES, WORD, ZERO, both, sql

C, L = "/api/clipper/", "/api/linkbooks/"
CLIP = {"at": "/identity/clip/authorize", "client": "chrome-clipper", "back": "https://mbnlgpdmielkeelgephcgpcipgjkhaeb.chromiumapp.org/", "scope": "clip", "target": None}
BOOK = {name: getattr(Connect, name) for name in CLIP}
URL = "https://news.example.com:8443/a/b?x=1#top"


class Clipper(Connect):
    def __init__(self, base):
        super().__init__(base)
        self.turn(CLIP)
        self.book = ZERO

    def turn(self, service):
        """換成另一種連線的同意頁。"""
        for name, value in service.items():
            setattr(self, name, value)

    def consent(self, ask=None, **fields):
        if self.client == "chrome-clipper":
            fields = {"books": None, "default_book": None, "scopes": "clip", **fields}
        return super().consent(ask, **fields)

    def tables(self):
        found = super().tables()
        change = lambda row: re.sub(r'("sha256": "NEW".*?"size": )\d+', r"\1 0", row)  # noqa: E731
        found["clipper_clipdraftimage"] = sorted(map(change, found["clipper_clipdraftimage"]))
        return found

    def stored(self):
        """還沒收藏完的圖片只比名稱和格式：Django 版的檔案其他人也能讀，Rust 版不行。"""
        root = FILES / self.folder / "documents"
        found = [f"{self.plain(str(path.relative_to(root)))} {describe(path.read_bytes())}" for path in (root / "staging").rglob("*") if path.is_file()]
        return sorted(found + [row for row in super().stored() if not re.match(r"staging/clip-[^/]+/", row)])

    def note(self, name, answer):
        """連線在 Django 沒有固定的順序，所以排好再比。"""
        if C + "connections/" in name and answer.raw[:1] == b"{":
            body = json.loads(answer.raw)
            body.get("connections", []).sort(key=lambda row: row["name"])
            answer.text = json.dumps(body, ensure_ascii=False)
            answer.raw = answer.text.encode()
        return super().note(name, answer)

    def show(self, name, answer):
        if answer.status == 413:  # Django 版是 400 的網頁
            self.steps.append((f"{self.who} {self.plain(name)[:300]}", "太大"))
            return answer
        super().show(name, answer)
        # 找不到的網頁和 405 的 Allow 寫法，在其他網址也不同（README 有寫）。
        said = re.sub(r", 'Allow': '[^']*'", "", self.steps[-1][1])
        if answer.status == 400 and said.endswith("ERROR PAGE") and "字字字" in name:
            said = "太大"
        self.steps[-1] = (self.steps[-1][0], re.sub(r"<!doctype html>.*找不到頁面.*", "ERROR PAGE", said) if C in name else said)
        return answer

    # ---- 擴充功能的請求
    def call(self, tokens, method, path, body=None, kind="Bearer ", type="application/json", browser=None, **headers):
        raw = body if isinstance(body, (bytes, str)) else "" if body is None else json.dumps(body, ensure_ascii=False)
        given = {"Content-Type": type, **headers}
        if tokens is not None:
            given["Authorization"] = kind + tokens.get("access_token", "")
        said = raw if isinstance(raw, str) else re.sub(rb"[^ -~]+", b".", raw[:160]).decode()
        answer = (browser or Browser(self.base, "192.0.2.71")).ask(method, C + path, raw, given)
        self.show(f"{method} {C}{path} {said[:400]} {kind if kind != 'Bearer ' else ''}", answer)
        try:
            return json.loads(answer.raw)
        except ValueError:
            return {}

    def draft(self, tokens):
        return self.call(tokens, "POST", "drafts/").get("id", ZERO)

    def picture(self, tokens, draft, name="a.png", content=b"", field="file"):
        line = "----km-clip"
        body = f'--{line}\r\nContent-Disposition: form-data; name="{field}"; filename="{name}"\r\nContent-Type: image/png\r\n\r\n'.encode() + content + f"\r\n--{line}--\r\n".encode()
        self.steps.append(("送出圖片", name))
        return self.call(tokens, "POST", f"drafts/{draft}/images/", body, type=f"multipart/form-data; boundary={line}").get("id", ZERO)

    def finish(self, tokens, draft, **changes):
        fields = {"url": URL, "title": "一篇 文章", "markdown": "內文。", **changes}
        done = self.call(tokens, "POST", f"drafts/{draft}/finish/", {key: value for key, value in fields.items() if value is not ...})
        if "id" in done:
            # 先看內文，新的圖片在兩邊才會用同樣的順序編號。
            self.show("內文", self.people["rt-admin"].get(f"/api/documents/{done['id']}/download/"))
            self.show("文件", self.people["rt-admin"].get(f"/api/documents/{done['id']}/"))
        return done

    def article(self, tokens, **changes):
        return self.finish(tokens, self.draft(tokens), **changes)

    def rows(self):
        return {row["name"]: row["id"] for row in self.do("GET", C + "connections/")["connections"]}


def signing(side):
    """同意頁和權杖。"""
    side.set("DELETE FROM allauth_idp_oidc_token; UPDATE documents_sitesettings SET require_admin_mfa = false")
    side.who = "rt-admin"
    side.page()
    side.do("GET", C + "connections/")
    for method, body in (("GET", None), ("PUT", {}), ("PUT", {"enabled": "x"}), ("PUT", {"enabled": True}), ("PUT", {"enabled": True}), ("PUT", {"enabled": False}), ("PUT", {"enabled": True}), ("POST", {})):
        side.do(method, "/api/admin/clipper/", body)
    for who in ("訪客", "rt-viewer", "rt-editor"):
        side.who = who
        side.page()
        for method, path in (("GET", C + "connections/"), ("DELETE", f"{C}connections/{ZERO}/"), ("POST", f"{C}connections/{ZERO}/stop/"), ("GET", "/api/admin/clipper/"), ("PUT", "/api/admin/clipper/")):
            side.do(method, path, {} if method == "PUT" else None)
    side.who = "rt-admin"
    side.set("UPDATE documents_sitesettings SET require_admin_mfa = true")
    side.page()
    side.do("GET", C + "connections/")
    side.set("UPDATE documents_sitesettings SET require_admin_mfa = false")
    for changes in ({}, {"client_id": "claude-code"}, {"client_id": "claude-code", "redirect_uri": BOOK["back"], "scope": "connect"}, {"redirect_uri": CLIP["back"][:-1]}, {"redirect_uri": None}, {"scope": "connect"}, {"scope": None}, {"scope": "clip connect"},
                    {"code_challenge": None}, {"code_challenge_method": "plain"}, {"resource": HOST + MCP}, {"resource": "https://evil.example/"}, {"prompt": "none"}, {"prompt": "login"}, {"prompt": "login consent"}, {"state": None}):
        side.page(**changes)
    for method in ("HEAD", "PUT", "DELETE", "OPTIONS"):
        side.page(method=method)
    for fields in ({"password": "wrong"}, {"password": None}, {"name": " "}, {"name": "x" * 41}, {"name": "a\0b"}, {"name": None}, {"days": 9999}, {"days": None}, {"connection": ZERO}, {"connection": "x"}, {"scopes": None}, {"scopes": "connect"}, {"otp": "x" * 21},
                   {"request": None}, {"request": "x"}, {"action": "deny"}, {"action": None}, {"name": "<b>\"'", "password": "x", "days": 365}):
        side.consent(**fields)
    side.send({"request": "x"}, csrf=False)
    code = side.code()
    for changes in ({"code_verifier": "x" * 50}, {"code_verifier": None}, {"redirect_uri": BOOK["back"]}, {"client_id": "x"}, {"client_id": "claude-code"}, {"client_id": "claude-code", "code_verifier": None}, {"resource": "https://evil.example/"}, {"client_secret": "x"}):
        side.exchange(code, **changes)
    tokens = side.exchange(code)
    side.call(tokens, "GET", "options/")
    side.exchange(code)
    side.call(tokens, "GET", "options/")
    side.refresh(tokens)
    side.consent(name="筆電")
    side.consent(name=" 筆電 ")
    tokens = side.connect(connection=side.rows()["筆電"], name="", days=30)
    side.refresh(tokens, client_id="claude-code")
    for changes in ({"scope": "connect"}, {"scope": "clip"}):
        fresh = side.refresh(tokens, **changes)
        tokens = fresh if "access_token" in fresh else tokens
    side.call(tokens, "GET", "options/")
    # 兩種連線的表單和權杖都不能混用。
    side.do("PUT", "/api/admin/linkbooks/", {"enabled": True})
    side.book = side.do("POST", L, {"title": "給工具的書"})["id"]
    side.turn(BOOK)
    tool = side.connect(name="工具")
    page = side.page()
    request = html.unescape(re.search(r'name="request" value="([^"]+)"', page.text)[1])
    side.turn(CLIP)
    fields = {"request": request, "scopes": "connect", "connection": "", "name": "混用", "days": 90, "password": WORD}
    for action in ("grant", "deny"):
        side.send({**fields, "action": action})
    request = html.unescape(re.search(r'name="request" value="([^"]+)"', side.page().text)[1])
    side.turn(BOOK)
    side.send({**fields, "request": request, "books": [side.book], "default_book": side.book, "action": "grant"})
    side.rpc(tool, "ping")
    side.rpc(tokens, "ping")
    side.refresh(tool, client_id="chrome-clipper")
    side.turn(CLIP)
    side.call(tool, "GET", "options/")
    side.do("GET", L + "connections/")
    # 撤銷。
    import urllib.parse
    for client in ("claude-code", "chrome-clipper"):
        body = urllib.parse.urlencode({"client_id": client, "token": tokens["refresh_token"]})
        side.show(f"撤銷 {client}", Browser(side.base, side.spread()).ask("POST", REVOKE, body, FORM))
        side.call(tokens, "GET", "options/")
    side.do("GET", C + "connections/")
    # 滿十個。
    side.set("""INSERT INTO clipper_clipconnection (id, user_id, client, name, grant_id, expires_at, created_at)
                SELECT md5('c' || n)::uuid, (SELECT id FROM users_user WHERE username = 'rt-admin'), 'chrome-clipper', '第 ' || n, '', '2026-01-01', '2026-01-01'::timestamptz + n * interval '1 hour' FROM generate_series(1, 9) n""")
    side.page()
    side.consent(name="第十一")
    side.do("GET", C + "connections/")
    side.set("DELETE FROM clipper_clipconnection WHERE name LIKE '第 %'")


def clipping(side):
    """擴充功能收藏文章。"""
    side.who = "rt-admin"
    side.tokens = tokens = side.connect(name="桌機")
    for kind in ("bearer ", "Bearer  ", "Basic ", ""):
        side.call(tokens, "GET", "options/", kind=kind)
    side.call(None, "GET", "options/")
    side.call({"access_token": "x"}, "GET", "options/")
    side.call({"access_token": tokens["refresh_token"]}, "GET", "options/")
    side.call(None, "GET", "options/", browser=side.people["rt-admin"])
    for method, path in (("POST", "options/"), ("GET", "check/"), ("GET", "drafts/"), ("GET", f"drafts/{ZERO}/"), ("GET", f"drafts/{ZERO}/images/"), ("GET", f"drafts/{ZERO}/finish/"), ("DELETE", "drafts/x/"), ("POST", "drafts/x/finish/"), ("PATCH", "check/")):
        for who in (tokens, None):
            side.call(who, method, path)
    side.show("用在別的地方", Browser(side.base, "192.0.2.71").ask("GET", "/api/documents/", headers={"Authorization": f"Bearer {tokens['access_token']}"}))
    for body in ({}, {"url": URL}, {"url": ""}, {"url": None}, {"url": 5}, {"url": "ftp://x"}, {"url": "https://u:p@x.com"}, {"url": "x" * 4001}, {"url": "https://x.com/" + "x" * 2000}, "{", "[]", ""):
        side.call(tokens, "POST", "check/", body)
    # 有圖片的文章；同一張送兩次只留一張。
    draft = side.draft(tokens)
    one, two = (save(scene(size), "PNG") for size in ((300, 200), (320, 210)))
    images = [side.picture(tokens, draft, *each) for each in (("a.png", one), ("b.png", two), ("a.png", one), ("moving.gif", animation("GIF", loop=0)), ("unused.webp", save(scene((90, 80)), "WEBP")))]
    for name, content in (("x.png", b"x"), ("empty.png", b""), ("broken.png", one[:900]), ("svg.svg", b"<svg/>")):
        side.picture(tokens, draft, name, content)
    side.picture(tokens, draft, "a.png", one, field="other")
    side.call(tokens, "POST", f"drafts/{draft}/images/", {})
    side.picture(tokens, ZERO, "a.png", one)
    category, tags = side.do("POST", "/api/categories/", {"name": "剪藏的"})["id"], [side.do("POST", "/api/tags/", {"name": name})["id"] for name in ("剪藏甲", "剪藏乙")]
    side.call(tokens, "GET", "options/")
    text = f"\n\n第一段 ![甲](clip-image:{images[0]})\n\n![乙](clip-image:{images[1]}) ![又](clip-image:{images[2]})\n\n![動](clip-image:{images[3]}) clip-image:none \n"
    for changes in ({"url": ...}, {"url": "x"}, {"title": ...}, {"title": " "}, {"title": "x" * 241}, {"markdown": ...}, {"markdown": ""}, {"markdown": None}, {"markdown": "a\0"}, {"markdown": f"clip-image:{ZERO}"}, {"category": ZERO}, {"category": "x"}, {"tags": [ZERO]}, {"tags": "x"}, {"tags": None},
                    {"author": "x" * 101}, {"author": None}, {"published_on": "x"}, {"published_on": ""}, {"published_on": 5}, {"published_on": "2026-02-30"}, {"published_on": "2026-01-02T00:00:00"}, {"again": "x"}, {"again": None}):
        side.finish(tokens, draft, **changes)
    done = side.finish(tokens, draft, markdown=text, title="  好   文章 ", author=" 某  人 ", published_on="2026-1-2", category=category, tags=tags)
    side.finished = done["id"]
    # 再問一次還是同一份。
    side.finish(tokens, draft, title="別的", markdown="別的")
    side.picture(tokens, draft, "a.png", one)
    side.call(tokens, "DELETE", f"drafts/{draft}/")
    side.finish(tokens, ZERO)
    # 收藏過的網址。
    same = "http://news.example.com:8443/a/b/?x=1"
    side.call(tokens, "POST", "check/", {"url": same})
    side.article(tokens, url=same)
    side.article(tokens, url=same, again=True, title="第二份", markdown="  \n 內文 \n")
    side.article(tokens, url=same)
    side.set("UPDATE documents_document SET is_trashed = true WHERE title = '第二份'")
    side.call(tokens, "POST", "check/", {"url": same})
    side.set("UPDATE documents_document SET is_trashed = false WHERE title = '第二份'")
    for n, changes in enumerate(({"markdown": "   "}, {"published_on": None, "author": "", "category": None, "tags": []}, {"published_on": "20260102"}, {"published_on": "2026-W01-1"}, {"url": "https://[::1]:8080/x"}, {"url": "https://例子.公司/路"}, {"title": "a/b:c?" + "長" * 230},
                                 {"markdown": f"[連結](/app/documents/{side.finished}/) ![圖](/api/images/{ZERO}/) ＃ \u3000"}, {"title": "\u2003"}, {"title": 5, "markdown": 6})):
        side.article(tokens, **{"url": f"https://many.example/{n}", **changes})
    # 大小和空間。
    side.set("UPDATE documents_sitesettings SET markdown_max_mb = 1, image_max_mb = 1")
    draft = side.draft(tokens)
    side.finish(tokens, draft, url="https://big.example/", markdown="字" * 400_000)
    side.picture(tokens, draft, "big.png", b"\x89PNG\r\n\x1a\n" + b"x" * 1_100_000)
    side.set("UPDATE documents_sitesettings SET storage_limit = 1")
    side.finish(tokens, draft, url="https://big.example/")
    side.picture(tokens, draft, "a.png", one)
    side.set("UPDATE documents_sitesettings SET storage_limit = NULL, markdown_max_mb = NULL, image_max_mb = NULL")
    side.finish(tokens, draft, url="https://big.example/", markdown="字" * 1_000_000)
    # 還原之後圖片不見了：什麼都不能留下。
    draft = side.draft(tokens)
    images = [side.picture(tokens, draft, *each) for each in (("a.png", one), ("b.png", two))]
    for path in (FILES / side.folder / "documents/staging" / f"clip-{draft}").iterdir():
        path.unlink()
    side.finish(tokens, draft, url="https://gone.example/", markdown=" ".join(f"clip-image:{id}" for id in images))
    side.call(tokens, "DELETE", f"drafts/{draft}/")
    side.call(tokens, "DELETE", f"drafts/{draft}/")
    # 一百張、十篇。
    draft = side.draft(tokens)
    side.set(f"INSERT INTO clipper_clipdraftimage (id, draft_id, sha256, format, width, height, size) SELECT md5('i' || n)::uuid, '{draft}', repeat('0', 64), 'png', 1, 1, 1 FROM generate_series(1, 100) n")
    side.picture(tokens, draft, "a.png", one)
    for _ in range(11):
        last = side.draft(tokens)
    side.set("UPDATE clipper_clipdraft SET created_at = now() - interval '25 hours'")
    side.finish(tokens, draft)
    side.draft(tokens)
    del last


def after(side):
    """收藏的文章在網站上。"""
    side.who = "rt-admin"
    path = f"/api/documents/{side.finished}/"
    side.do("GET", path)
    version = side.do("GET", path)["current_version"]["id"]
    for title in ("好 文章", "x"):
        side.do("POST", path + "publication/", {"version": version, "title": title})
    side.do("PUT", "/api/admin/clipper/", {"enabled": False})
    side.do("POST", path + "publication/", {"version": version, "title": "好 文章"})
    side.do("GET", path)
    side.do("GET", C + "connections/")
    side.call(side.tokens, "GET", "options/")
    side.page()
    side.do("PUT", "/api/admin/clipper/", {"enabled": True})
    side.set("UPDATE documents_sitesettings SET require_admin_mfa = true")
    side.call(side.tokens, "GET", "options/")
    side.set("UPDATE documents_sitesettings SET require_admin_mfa = false")
    for row in ("?category=account", ""):
        side.do("GET", "/api/admin/audit/" + row)
    side.do("DELETE", path)
    side.do("GET", path)
    side.call(side.tokens, "POST", "check/", {"url": URL})
    side.do("POST", f"/api/trash/{side.finished}/delete/", {"title": "好 文章", "confirm": True})
    # 停用和刪除連線；文章留著。
    rows = side.rows()
    side.do("GET", f"{C}connections/{ZERO}/")
    for where in (ZERO, "x"):
        side.do("DELETE", f"{C}connections/{where}/")
        side.do("POST", f"{C}connections/{where}/stop/")
    mine = f"{C}connections/{rows['桌機']}/"
    side.do("POST", mine + "stop/")
    side.call(side.tokens, "GET", "options/")
    side.tokens = side.connect(connection=rows["桌機"])
    other = side.connect(name="另一台")
    draft = side.draft(side.tokens)
    side.finish(other, draft)
    side.call(other, "DELETE", f"drafts/{draft}/")
    side.set("UPDATE clipper_clipconnection SET expires_at = now() WHERE name = '另一台'")
    side.call(other, "GET", "options/")
    side.refresh(other)
    side.do("DELETE", mine)
    side.call(side.tokens, "GET", "options/")
    side.do("GET", C + "connections/")


def losing(side):
    """不再是使用中的管理員，連線馬上不能用，恢復之後也一樣。"""
    second = Browser(side.base, "192.0.2.80")
    second.get("/accounts/login/")
    assert second.form("/accounts/login/", login="rt-admin2@example.com", password=WORD).status == 302
    side.people["rt-admin2"], side.who = second, "rt-admin"
    tokens = side.connect(name="會停用的")
    target = sql(side.database, "SELECT id FROM users_user WHERE username = 'rt-admin'").strip()
    page = second.get(f"/accounts/manage/{target}/")
    side.steps.append(("成員頁", str(page.status)))
    for fields in ({"action": "role", "role": "editor"}, {"action": "role", "role": "admin"}):
        answer = second.form(f"/accounts/manage/{target}/", **fields)
        if "password" in answer.text and answer.status == 200:
            answer = second.form(f"/accounts/manage/{target}/", password=WORD, **fields)
        side.steps.append((str(fields), f"{answer.status} {side.plain(answer.location or '')}"))
        side.call(tokens, "GET", "options/")
        side.steps.append(("角色", sql(side.database, f"SELECT role FROM users_user WHERE id = '{target}'") + sql(side.database, "SELECT name, grant_id = '' FROM clipper_clipconnection ORDER BY name")))
    side.people["rt-admin"] = side.sign_in("rt-admin")


def limits(side):
    """次數限制：每小時存 120 次。"""
    side.who = "rt-admin"
    tokens = side.connect(name="算次數")
    # 次數依時鐘的每小時計算，不要跨過去。
    if time.time() % 3600 > 3560:
        time.sleep(3601 - time.time() % 3600)
    browser = Browser(side.base, "192.0.2.92")
    answers = [browser.ask("POST", C + "drafts/", "", {"Authorization": f"Bearer {tokens['access_token']}"}).status for _ in range(121)]
    side.steps.append(("次數", str(answers)))
    side.call(tokens, "POST", "drafts/")
    side.call(tokens, "GET", "options/")


theirs, mine, wrong = both(Clipper, *map(whole, (signing, clipping, after, losing, limits)))
wrong += any(hasattr(side, "broken") for side in (theirs, mine))
sys.exit(bool(wrong))
