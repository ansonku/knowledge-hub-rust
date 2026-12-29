"""Google 登入：前往 Google、回來、綁定、解除，以及各種不該成功的情況。由 google.sh 執行。"""
import base64
import email
import email.policy
import hashlib
import hmac
import json
import re
import struct
import subprocess
import sys
import time
import urllib.parse

from browser import Browser
from pair import FILES, WORD, Side, both, sql

LOGIN, CONNECT, LINKED = "/accounts/google/login/", "/accounts/google/connect/", "/accounts/3rdparty/"


def totp(secret):
    # 不要在換下一組驗證碼的前一刻送出。
    if time.time() % 30 > 26:
        time.sleep(4.5)
    digest = hmac.new(base64.b32decode(secret), struct.pack(">Q", int(time.time()) // 30), hashlib.sha1).digest()
    at = digest[-1] & 15
    return f"{(struct.unpack('>I', digest[at:at + 4])[0] & 0x7FFFFFFF) % 10**6:06}"


def segment(value):
    return base64.urlsafe_b64encode(json.dumps(value).encode()).decode().rstrip("=")


class Google(Side):
    def __init__(self, base):
        super().__init__(base)
        self.fresh()

    def fresh(self, name=None):
        """換一個新的瀏覽器；有名字就先用密碼登入。"""
        self.web = self.sign_in(name) if name else Browser(self.base, "192.0.2.9")
        self.who = name or "訪客"

    def page(self, name, answer):
        text = re.sub(r'(csrfmiddlewaretoken" value=")[^"]+', r"\1TOKEN", answer.text)
        text = re.sub(r"\s+", " ", re.sub(r"<!--.*?-->", "", text))
        # 只比主要內容：外框在其他測試比過了。
        main = re.search(r"<main.*?</main>", text)
        text = re.sub(r" ?(<[^>]*?) ?> ?", r"\1>", main[0] if main else text)
        # 自動編號的 id 兩邊不一定相同。
        text = re.sub(r'(name="account" value=")\d+', r"\1N", text)
        text = re.sub(r'("csrf_token":")[^"]+', r"\1TOKEN", text)
        if answer.status >= 400 and not main and "json" not in (answer.headers.get("Content-Type") or ""):
            text = "ERROR PAGE"
        place = answer.location or ""
        if place.startswith("https://accounts.google.com/"):
            query = dict(urllib.parse.parse_qsl(place.partition("?")[2]))
            assert len(query["code_challenge"]) == 43 and len(query["state"]) == 16, query
            query.update(code_challenge="…", state="…", scope=" ".join(sorted(query["scope"].split())))
            place = place.partition("?")[0] + str(sorted(query.items()))
        headers = [f"{key}: {answer.headers.get(key)}" for key in ("Referrer-Policy", "Cache-Control") if "callback" in name]
        self.steps.append((f"{self.who} {name}", self.plain(f"{answer.status} {place} {headers} {text}")))
        return answer

    def get(self, path, name=None):
        return self.page(name or f"GET {path}", self.web.get(path))

    def post(self, path, name=None, **fields):
        if "csrftoken" not in self.web.cookies:
            self.web.get("/accounts/login/")
        return self.page(name or f"POST {path} {fields}", self.web.form(path, **fields))

    def come_back(self, start, name, sub="google-1", status=200, body=None, claims=None, state=None, **query):
        """Google 把人送回來。"""
        sent = dict(urllib.parse.parse_qsl((start.location or "").partition("?")[2]))
        told = {"iss": "https://accounts.google.com", "aud": "test-client", "exp": int(time.time()) + 600, "iat": int(time.time()) - 5,
                "sub": sub, "email": "someone@example.com", "email_verified": True, "name": "某人", **(claims or {})}
        told = {key: value for key, value in told.items() if value is not None}
        if body is None:
            body = {"access_token": "secret-access", "token_type": "Bearer", "id_token": f"{segment({'alg': 'RS256', 'kid': 'x'})}.{segment(told)}.c2ln"}
        order = {"status": status, "body": body if isinstance(body, str) else json.dumps(body), "challenge": sent.get("code_challenge"), "redirect_uri": sent.get("redirect_uri")}
        if not query:
            query = {"code": base64.urlsafe_b64encode(json.dumps(order).encode()).decode()}
        query["state"] = sent.get("state", "") if state is None else state
        answer = self.page(f"callback {name}", self.web.get(f"{LOGIN}callback/?{urllib.parse.urlencode(query)}"))
        self.page(f"callback {name} 之後 /api/auth/me", self.web.get("/api/auth/me"))
        return answer

    def confirm(self, start, **fields):
        """再次確認身分，之後會接著做原本的事。"""
        page, _, query = start.location.partition("?")
        return self.page(f"確認身分 {page}", self.web.form(page, next=dict(urllib.parse.parse_qsl(query))["next"], **(fields or {"password": WORD})))

    def link(self, name, sub):
        self.fresh(name)
        return self.come_back(self.confirm(self.post(CONNECT)), f"綁定 {sub}", sub)

    def tables(self):
        found = super().tables()
        # 兩邊差一兩秒產生的內容。
        shorten = lambda row: re.sub(r'"(exp|iat)": \d+', r'"\1": N', row)
        return {name: [shorten(row) for row in rows] for name, rows in found.items()}

    def letters(self):
        if self.folder == "rust":
            raw = [path.read_bytes() for path in sorted((FILES / "rust/mail").glob("*"), key=lambda path: path.stat().st_mtime_ns)]
        else:
            shown = subprocess.run(["docker", "exec", "km-rust-google-django", "sh", "-c", "cat $(ls -tr /tmp/hub-mail/*)"], capture_output=True, text=True)
            raw = [part.strip().encode() for part in shown.stdout.split("-" * 79) if part.strip()]
        read = [email.message_from_bytes(part, policy=email.policy.default) for part in raw]
        for mail in read:
            body = re.sub(r"\d+年\d+月\d+日 \d+:\d+", "TIME", mail.get_content().replace("\r\n", "\n").strip())
            self.steps.append(("信件", f"{mail['to']} {mail['subject']} {body}"))


def visiting(side):
    for path in (LOGIN, f"{LOGIN}?process=connect", f"{LOGIN}callback/", f"{LOGIN}callback/?state=x&code=y", CONNECT, LINKED, "/accounts/login/",
                 f"{LOGIN}token/", f"{LINKED}login/cancelled/", f"{LINKED}login/error/"):
        side.get(path)
    side.post(CONNECT)
    side.post(LOGIN)
    side.post(LOGIN, process="connect")
    side.page("沒有 CSRF", side.web.ask("POST", LOGIN, "", {"Content-Type": "application/x-www-form-urlencoded"}))
    side.fresh()
    # 沒有綁定的 Google 帳號：不會建立帳號，也不會用電子郵件去對應。
    side.come_back(side.post(LOGIN), "沒有綁定")
    side.come_back(side.post(LOGIN), "電子郵件和成員相同", claims={"email": "rt-editor@example.com"})
    side.come_back(side.post(f"{LOGIN}?process=connect", process="connect"), "訪客假裝要綁定")


def refused(side):
    side.fresh()
    now = int(time.time())
    for name, options in {
        "取消": {"error": "access_denied"}, "其他錯誤": {"error": "server_error"}, "沒有代碼": {"scope": "x"},
        "state 錯誤": {"state": "nope", "code": "x"}, "取消而且 state 錯誤": {"state": "nope", "error": "access_denied"},
        "Google 回 400": {"status": 400}, "Google 回 500": {"status": 500}, "Google 回 201": {"status": 201}, "不是 JSON": {"body": "<html>"},
        "沒有 access_token": {"body": {"id_token": "a.b.c"}}, "沒有 id_token": {"body": {"access_token": "x"}},
        "id_token 壞掉": {"body": {"access_token": "x", "id_token": "abc"}}, "id_token 不是 JSON": {"body": {"access_token": "x", "id_token": "e30.YWJj.c2ln"}},
        "發行者錯誤": {"claims": {"iss": "https://evil.example"}}, "沒有發行者": {"claims": {"iss": None}},
        "給別的網站": {"claims": {"aud": "other"}}, "給好幾個網站": {"claims": {"aud": ["other", "test-client"]}}, "沒有對象": {"claims": {"aud": None}},
        "過期": {"claims": {"exp": now - 100}},
    }.items():
        side.come_back(side.post(LOGIN), name, **options)
    # 同一個 state 只能用一次。
    start = side.post(LOGIN)
    side.come_back(start, "第一次")
    side.come_back(start, "第二次")
    # 有編號的 ID token 只能用一次。
    for name in ("有編號", "重複的編號"):
        side.come_back(side.post(LOGIN), name, claims={"jti": "one-time"})
    # 別的瀏覽器開始的，不能在這裡完成。
    start = side.post(LOGIN)
    side.fresh()
    side.come_back(start, "換了瀏覽器")


def linking(side):
    side.fresh("rt-editor")
    side.get(LINKED)
    side.get(CONNECT)
    side.come_back(side.post(f"{LOGIN}?process=connect", process="connect"), "沒有確認身分就綁定")
    side.fresh("rt-editor")
    start = side.confirm(side.post(CONNECT))
    side.come_back(start, "綁定")
    side.get(LINKED, "綁定之後")
    side.come_back(side.post(CONNECT), "再綁定一次同一個")
    side.come_back(side.post(CONNECT), "再綁定另一個", "google-2")
    side.get(LINKED, "兩個帳號")
    side.link("rt-viewer", "google-1")
    side.get(LINKED, "別人的 Google 帳號")
    side.link("rt-viewer", "google-3")
    # 開始之後換了人登入。
    side.fresh("rt-viewer")
    start, cookies = side.confirm(side.post(CONNECT)), dict(side.web.cookies)
    sql(side.database, "UPDATE users_user SET session_version = session_version + 1 WHERE username = 'rt-viewer'")
    side.come_back(start, "途中被登出", "google-4")
    assert cookies


def entering(side):
    side.fresh()
    side.come_back(side.post(LOGIN), "用 Google 登入")
    side.fresh()
    side.come_back(side.post(LOGIN, next="/app/documents/"), "登入後到指定的頁面", "google-3")
    side.fresh()
    side.come_back(side.post(LOGIN, next="https://evil.example/"), "不會到別的網站", "google-3")
    side.come_back(side.post(LOGIN), "已經登入，換成另一個人", "google-1")
    side.come_back(side.post(LOGIN), "已經登入，同一個人", "google-1")
    side.come_back(side.post(LOGIN), "已經登入，沒有綁定的 Google", "google-9")
    # 停用的帳號。
    sql(side.database, "UPDATE users_user SET is_active = false WHERE username = 'rt-viewer'")
    side.fresh()
    side.come_back(side.post(LOGIN), "停用的帳號", "google-3")
    sql(side.database, "UPDATE users_user SET is_active = true WHERE username = 'rt-viewer'")


def with_mfa(side):
    side.fresh("rt-editor")
    before = list(side.steps)
    page = side.confirm(side.post("/accounts/2fa/totp/activate/", code=""), password=WORD)
    secret = re.search(r"\b[A-Z2-7]{32}\b", page.text)
    if not secret:
        page = side.web.get("/accounts/2fa/totp/activate/")
        secret = re.search(r"\b[A-Z2-7]{32}\b", page.text)
    side.steps[:] = before  # 啟用雙因素驗證的頁面在 accounts.sh 比過了，內容每次不同
    done = side.web.form("/accounts/2fa/totp/activate/", code=totp(secret[0]))
    assert done.status == 200 and "復原碼" in done.text, done.text[-500:]
    # 剛才確認身分用的是密碼，現在要用驗證碼。
    side.post(CONNECT, "剛啟用雙因素驗證就綁定")
    side.fresh()
    side.come_back(side.post(LOGIN), "用 Google 登入還要驗證碼")
    time.sleep(31 - time.time() % 30)  # 同一組驗證碼不能用兩次
    side.page("輸入驗證碼", side.web.form("/accounts/2fa/authenticate/", code=totp(secret[0])))
    side.get("/api/auth/me")
    sql(side.database, "DELETE FROM mfa_authenticator WHERE user_id = (SELECT id FROM users_user WHERE username = 'rt-editor')")


def unlinking(side):
    side.fresh("rt-editor")
    first, second = (sql(side.database, f"SELECT id FROM socialaccount_socialaccount WHERE uid = '{uid}'").strip() for uid in ("google-1", "google-2"))
    theirs = sql(side.database, "SELECT id FROM socialaccount_socialaccount WHERE uid = 'google-3'").strip()
    for name, account in {"沒有選": "", "不是數字": "abc", "別人的": theirs}.items():
        side.post(LINKED, f"解除 {name}", account=account)
    side.confirm(side.post(LINKED, "解除第一個", account=first))
    side.get(LINKED, "解除之後")
    # 沒有密碼的人不能解除最後一個。
    kept = sql(side.database, "SELECT password FROM users_user WHERE username = 'rt-editor'").strip()
    side.post(LINKED, "解除最後一個", account=second)
    side.get(LINKED, "全部解除")
    side.link("rt-editor", "google-5")
    sql(side.database, "UPDATE users_user SET password = '!unusable' WHERE username = 'rt-editor'")
    side.fresh()
    side.come_back(side.post(LOGIN), "沒有密碼的人登入", "google-5")
    last = sql(side.database, "SELECT id FROM socialaccount_socialaccount WHERE uid = 'google-5'").strip()
    side.post(LINKED, "沒有密碼時解除最後一個", account=last)
    side.post(CONNECT, "沒有密碼時綁定")
    sql(side.database, f"UPDATE users_user SET password = '{kept}' WHERE username = 'rt-editor'")
    side.letters()


sys.exit(both(Google, visiting, refused, linking, entering, with_mfa, unlinking)[2] > 0)
