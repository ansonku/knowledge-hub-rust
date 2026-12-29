"""用同一套操作（登入、改密碼、雙因素驗證、管理成員…）分別測試 Django 和 Rust，每一步的結果都要相同。

會重建 rt- 開頭的測試帳號；只能用在 Rust 版自己的資料庫。執行：contract-tests/accounts.sh
"""
import atexit
import base64
import difflib
import email
import email.policy
import glob
import hashlib
import hmac
import json
import os
import random
import re
import struct
import subprocess
import sys
import time

from browser import Browser

HERE = os.path.dirname(os.path.abspath(__file__))
DJANGO, RUST = os.environ.get("REFERENCE_URL", "http://127.0.0.1:18092"), os.environ.get("BASE_URL", "http://127.0.0.1:18091")
MAIL = os.environ.get("MAIL_DIR", os.path.join(HERE, "../data/mail"))
WORD, OTHER = "Rust-test-7391", "Another-test-5528"


def compose(*command, text=None):
    done = subprocess.run(["docker", "compose", "--profile", "reference", "exec", "-T", *command], cwd=os.path.join(HERE, ".."), input=text, capture_output=True, text=True)
    return done.stdout


def django(script):
    with open(os.path.join(HERE, script)) as source:
        return compose("django", "python", "manage.py", "shell", text=source.read())


def letters(base):
    if base == RUST:
        raw = [open(path, "rb").read() for path in sorted(glob.glob(f"{MAIL}/*"), key=os.path.getmtime)]
    else:
        raw = [part.strip().encode() for part in compose("django", "sh", "-c", "cat $(ls -tr /tmp/hub-mail/*) 2>/dev/null").split("-" * 79) if part.strip()]
    read = [email.message_from_bytes(part, policy=email.policy.default) for part in raw]
    return [(mail["to"], mail["subject"], mail["from"], mail.get_content().replace("\r\n", "\n").strip()) for mail in read]


def clear_mail():
    for path in glob.glob(f"{MAIL}/*"):
        os.unlink(path)
    compose("django", "sh", "-c", "rm -f /tmp/hub-mail/*")


def totp(secret):
    # 不要在換下一組驗證碼的前一刻送出。
    if time.time() % 30 > 26:
        time.sleep(4.5)
    digest = hmac.new(base64.b32decode(secret), struct.pack(">Q", int(time.time()) // 30), hashlib.sha1).digest()
    at = digest[-1] & 15
    return f"{(struct.unpack('>I', digest[at:at + 4])[0] & 0x7fffffff) % 10**6:06}"


def plain(text):
    """把每次都不同的部分換成固定的字。"""
    text = re.sub(r'(csrfmiddlewaretoken" value=|csrf_token":)"\w+"', r'\1"TOKEN"', text)
    text = re.sub(r"[0-9a-f]{8}-[0-9a-f-]{27}", "UUID", text)
    text = re.sub(r"\b[0-9a-f]{32}-([a-z0-9]+-[0-9a-f]{32}|set-password)\b", lambda m: "RESET" if m[1] != "set-password" else "SET", text)
    text = re.sub(r"UUID/[\w:-]{40,}/", "UUID/LINK/", text)
    text = re.sub(r"\d{4}-\d\d-\d\dT[\d:.]+Z", "TIME", text)
    text = re.sub(r"\d{4}/\d\d/\d\d( \d\d:\d\d)?", "TIME", text)
    text = re.sub(r"\d{4}年\d+月\d+日 [\d:]+", "TIME", text)
    # 已知差異：Django 版的範本少了 .instance，啟用日期和上次使用的時間一直是空的。
    text = re.sub(r'(<p class="muted">)(TIME)? 啟用( · 上次使用驗證碼：TIME)?', r"\1啟用", text)
    text = re.sub(r"(?<![A-Z0-9-])[A-HJ-NP-Z2-9]{4}-[A-HJ-NP-Z2-9]{4}(?![A-Z0-9-])", "CODE", text)
    text = re.sub(r'data:image/svg\+xml;base64,[\w+/=]+', "PICTURE", text)
    text = re.sub(r'data-copy="[A-Z2-7]{32}"|([A-Z2-7]{4} ){7}[A-Z2-7]{4}', "SECRET", text)
    text = re.sub(r'"id":\d+', '"id":N', text)
    text = re.sub(r"192\.0\.2\.\d+", "ADDRESS", text)
    return re.sub(r"\s+", " ", re.sub(r">\s+<", "><", text)).strip()


def seen(answer):
    cookies = sorted(re.sub(r"=[^;]*", "", c.split(";")[0]) + ";" + ";".join(sorted(x.strip().lower() for x in c.split(";")[1:] if "expires" not in x)) for c in answer.set_cookies)
    kind = (answer.headers.get("Content-Type") or "").split(";")[0]
    body = plain(answer.text) if answer.status not in (301, 302) else ""
    if answer.status in (400, 403, 404, 405) and "<title>" in body and 'lang="zh' not in body:
        body = "ERROR PAGE"
    return {"status": answer.status, "location": plain(answer.location or ""), "cookies": cookies, "type": kind if body else "", "referrer": answer.headers.get("Referrer-Policy"),
            "retry": answer.headers.get("Retry-After"), "body": body}


def scenario(base):
    steps = []
    octet = iter(random.sample(range(1, 250), 60))

    def browser():
        return Browser(base, f"192.0.2.{next(octet)}")

    def note(name, answer):
        steps.append((name, seen(answer)))
        return answer

    def sign_in(name, password=WORD, **more):
        b = browser()
        b.get("/accounts/login/")
        note(f"登入 {name}", b.form("/accounts/login/", login=f"{name}@example.com", password=password, **more))
        return b

    # ---- 沒有登入
    a = browser()
    pages = ["", "login/", "login/?next=/app/x/%3Fa=1", "login/?next=//evil.example", "logout/", "logout/?next=/a", "password/change/", "password/reset/", "password/reset/done/",
             "password/reset/key/done/", "password/reset/key/abc-def/", "password/reset/key/x/", "reauthenticate/", "reauthenticate/?next=/app/", "inactive/", "signup/", "manage/",
             "manage/00000000-0000-0000-0000-000000000000/", "activate/00000000-0000-0000-0000-000000000000/", "activate/00000000-0000-0000-0000-000000000000/x/",
             "2fa/", "2fa/authenticate/", "2fa/trust/", "2fa/reauthenticate/", "2fa/totp/activate/", "2fa/totp/deactivate/", "2fa/recovery-codes/regenerate/",
             "3rdparty/", "3rdparty/login/cancelled/", "3rdparty/login/error/", "google/login/", "google/login/callback/", "google/login/token/", "email/", "password/set/", "nothing/", "login"]
    for page in pages:
        note(f"訪客 {page}", a.get(f"/accounts/{page}"))
    for path in ("/api/auth/me", "/api/users/", "/api/users/00000000-0000-0000-0000-000000000000/", "/api/admin/security/", "/api/setup/", "/api/site/"):
        note(f"訪客 {path}", browser().get(path))
        note(f"訪客 DELETE {path}", a.json("DELETE", path, ""))
    for path in ("verify", "complete"):
        note(f"訪客 setup {path}", a.json("POST", f"/api/setup/{path}", "{}"))
        note(f"訪客 GET setup {path}", a.get(f"/api/setup/{path}"))
    note("沒有 cookie 的表單", browser().form("/accounts/login/", login="a"))
    b = browser()
    b.get("/accounts/login/")
    good = b.cookies["csrftoken"]
    for name, token in (("錯的", "x" * 64), ("太短的", "x"), ("怪字元的", "-" * 64), ("空的", "")):
        note(f"{name} token", b.form("/accounts/login/", csrfmiddlewaretoken=token))
    note("別的來源", b.ask("POST", "/accounts/login/", f"csrfmiddlewaretoken={good}", {"Content-Type": "application/x-www-form-urlencoded", "Origin": "http://evil.example"}))

    # ---- 登入表單
    b = browser()
    b.get("/accounts/login/")
    for fields in ({}, {"login": "x", "password": "y"}, {"login": 'a<"@b', "password": " "}, {"login": "a" * 320 + "@example.com", "password": "y", "remember": "on"},
                   {"login": "nobody@example.com", "password": "y"}, {"login": "rt-viewer@example.com", "password": "wrong", "next": "/app/<x>"}, {"login": "rt-viewer@example.com", "password": WORD + " "}):
        note(f"登入 {str(fields)[:60]}", b.form("/accounts/login/", **fields))
    b = browser()
    b.get("/accounts/login/")
    for n in range(6):
        note(f"猜密碼 {n}", b.form("/accounts/login/", login="rt-locked@example.com", password="wrong"))
    note("猜太多次後用對的密碼", b.form("/accounts/login/", login="RT-Locked@example.com", password=WORD))
    sign_in("rt-off")
    b = sign_in("RT-Viewer", remember="on", next="/app/y/")
    for page in pages:
        note(f"會員 {page}", b.get(f"/accounts/{page}"))
        if page.startswith("logout"):
            continue
    for path in ("/api/auth/me", "/api/users/", "/api/admin/security/", "/api/site/"):
        note(f"會員 {path}", b.get(path))
    for body in ('{"display_name":"  新名字 <b>  "}', '{"display_name":"%s"}' % ("字" * 151), "{}", '{"display_name":5}', "[]", "{", '{"a":1,}', '{"a" 1}', '{"display_name":"\\ud800"}', '{"display_name":"a\\u0000"}', '{"display_name":"rt"}'):
        note(f"改名 {body[:40]}", b.json("PATCH", "/api/auth/me", body))
    note("改名 純文字", b.ask("PATCH", "/api/auth/me", "x", {"Content-Type": "text/plain", "X-CSRFToken": b.cookies["csrftoken"]}))
    note("改名 沒有 token", b.ask("PATCH", "/api/auth/me", "{}", {"Content-Type": "application/json"}))
    note("改名 錯的 token", b.ask("PATCH", "/api/auth/me", "{}", {"Content-Type": "application/json", "X-CSRFToken": "x" * 32}))
    note("改名 別的來源", b.ask("PATCH", "/api/auth/me", "{}", {"Content-Type": "application/json", "X-CSRFToken": b.cookies["csrftoken"], "Origin": "http://evil.example"}))

    # ---- 改密碼
    for fields in ({}, {"oldpassword": "x", "password1": "rt-viewer", "password2": "b"}, {"oldpassword": WORD, "password1": "12345678", "password2": "12345678"}, {"oldpassword": WORD, "password1": OTHER, "password2": "b"}):
        note(f"改密碼 {fields}", b.form("/accounts/password/change/", **fields))
    other = sign_in("rt-viewer")
    old = b.cookies["sessionid"]
    note("改密碼成功", b.form("/accounts/password/change/", oldpassword=WORD, password1=OTHER, password2=OTHER))
    steps.append(("改密碼後換新的 session", {"body": str(b.cookies["sessionid"] != old)}))
    note("改密碼後的頁面", b.get("/accounts/password/change/"))
    note("改密碼第六次", b.form("/accounts/password/change/"))
    note("其他裝置已登出", other.get("/api/auth/me"))
    note("登出", b.form("/accounts/logout/", next="/bye/"))
    note("登出後", b.get("/api/auth/me"))

    # ---- 忘記密碼
    clear_mail()
    b = browser()
    b.get("/accounts/password/reset/")
    for address in ("", "zz", "nobody@example.com", "rt-off@example.com", "RT-viewer@example.com"):
        note(f"忘記密碼 {address}", b.form("/accounts/password/reset/", email=address))
    mails = letters(base)
    link = re.search(r"http://localhost:18080(\S+)", mails[-1][3])[1]
    c = sign_in("rt-editor")
    note("別人登入時開連結", c.get(link))
    note("別人登入時的設定頁", c.get(re.sub(r"-[a-z0-9]+-[0-9a-f]+/$", "-set-password/", link)))
    note("登入的人已登出", c.get("/api/auth/me"))
    note("重設連結", b.get(link + "?next=/app/z/"))
    form = re.sub(r"-[a-z0-9]+-[0-9a-f]+/$", "-set-password/", link)
    note("重設頁", b.get(form))
    note("改壞的連結", browser().get(link[:-3] + "xx/"))
    note("沒有連結直接開", browser().get(form))
    for fields in ({}, {"password1": "short", "password2": "short"}, {"password1": WORD, "password2": "b"}, {"password1": WORD, "password2": WORD}):
        note(f"重設 {fields}", b.form(form, **fields))
    note("重設完成頁", b.get("/accounts/password/reset/key/done/"))
    note("重設連結只能用一次", browser().get(link))

    # ---- 管理員與再次確認身分
    a = sign_in("rt-admin")
    note("管理前先確認", a.form("/accounts/manage/", username="rt-new", email="rt-new@example.com", role="viewer", display_name="新人"))
    for path in ("/accounts/reauthenticate/?next=%2Faccounts%2Fmanage%2F", "/accounts/2fa/reauthenticate/?next=/app/"):
        note(f"確認頁 {path}", a.get(path))
    note("確認 空的", a.form("/accounts/reauthenticate/", next="/accounts/manage/"))
    note("確認 錯的", a.form("/accounts/reauthenticate/", password="x", next="/accounts/manage/"))
    note("確認後接著邀請", a.form("/accounts/reauthenticate/", password=WORD, next="/accounts/manage/"))
    note("成員清單", a.get("/api/users/?q=rt-"))
    note("訊息只顯示一次", a.get("/api/users/?q=rt-&status=pending"))
    for query in ("", "page=2", "page=x", "role=admin&q=rt", "role=zz&q=RT", "status=active&q=rt", "status=disabled", "q=%25", "q=_", "q=%00rt-off", "q=%E6%B8%AC%E8%A9%A6"):
        note(f"成員 {query}", a.get(f"/api/users/?{query}"))
    for fields in ({}, {"username": "a b", "email": "x", "role": "z", "display_name": "q" * 151}, {"username": "rt-viewer", "email": "RT-viewer@example.com", "role": "viewer"},
                   {"username": "u" * 151, "email": "a@b.co", "role": "editor"}):
        note(f"邀請 {str(fields)[:50]}", a.form("/accounts/manage/", **fields))
        note("邀請的錯誤", a.get("/api/users/?q=rt-new"))
    ids = {u["username"]: u["id"] for u in json.loads(a.get("/api/users/?q=rt-").text)["results"]}
    mails += letters(base)
    clear_mail()

    def act(name, **fields):
        note(f"操作 {name} {fields}", a.form(f"/accounts/manage/{ids[name]}/", **fields))
        note("操作結果", a.get(f"/api/users/{ids[name]}/"))

    act("rt-new", action="resend")
    act("rt-new", action="enable")
    act("rt-new", action="password")
    act("rt-new")
    act("rt-new", action="zz", role="q", reason="x" * 501)
    act("rt-new", action="role")
    act("rt-new", action="mfa", reason="r")
    act("rt-new", action="mfa", reason="r", verified="on")
    act("rt-admin", action="disable")
    act("rt-admin", action="role", role="viewer")
    act("rt-viewer", action="role", role="editor")
    act("rt-viewer", action="resend")
    act("rt-viewer", action="password")
    act("rt-off", action="password")
    act("rt-off", action="enable")
    victim = sign_in("rt-off")
    note("啟用後可以使用", victim.get("/api/auth/me"))
    act("rt-off", action="disable")
    note("停用後立刻登出", victim.get("/api/auth/me"))
    note("沒有這個人", a.form("/accounts/manage/00000000-0000-0000-0000-000000000000/", action="enable"))
    note("沒有這個人 API", a.get("/api/users/00000000-0000-0000-0000-000000000000/"))
    note("管理 GET", a.get("/accounts/manage/"))
    note("管理一人 GET", a.get(f"/accounts/manage/{ids['rt-off']}/"))
    e = sign_in("rt-editor")
    for path in ("/api/users/", "/accounts/manage/", f"/accounts/manage/{ids['rt-off']}/"):
        note(f"編輯者 {path}", e.get(path))
    note("編輯者邀請", e.form("/accounts/manage/", username="x"))

    # ---- 啟用帳號
    mails_2 = letters(base)
    links = [re.search(r"http://localhost:18080(\S+)", mail[3])[1] for mail in mails_2 if "activate" in mail[3]]
    n = browser()
    note("舊的啟用連結", n.get(re.search(r"http://localhost:18080(\S+)", next(m for m in mails if "activate" in m[3])[3])[1]))
    note("沒有連結的啟用頁", n.get(f"/accounts/activate/{ids['rt-new']}/"))
    note("啟用連結", n.get(links[-1]))
    note("啟用頁", n.get(f"/accounts/activate/{ids['rt-new']}/"))
    for fields in ({}, {"new_password1": "a", "new_password2": "b"}, {"new_password1": "rt-new12", "new_password2": "rt-new12"}, {"new_password1": WORD, "new_password2": WORD}):
        note(f"啟用 {fields}", n.form(f"/accounts/activate/{ids['rt-new']}/", **fields))
    note("啟用後的登入頁", n.get("/accounts/login/"))
    note("啟用後登入", n.form("/accounts/login/", login="rt-new@example.com", password=WORD))
    note("連結不能再用", n.get(links[-1]))

    # ---- 雙因素驗證
    m = sign_in("rt-admin2")
    other = sign_in("rt-admin2")
    note("雙因素首頁", m.get("/accounts/2fa/"))
    note("啟用前先確認", m.get("/accounts/2fa/totp/activate/?next=/app/admin/"))
    note("啟用的確認頁", m.get("/accounts/reauthenticate/?next=/accounts/2fa/totp/activate/"))
    note("確認身分", m.form("/accounts/reauthenticate/", password=WORD, next="/accounts/2fa/totp/activate/"))
    page = note("掃描頁", m.get("/accounts/2fa/totp/activate/"))
    secret = re.search(r'data-copy="([A-Z2-7]{32})"', page.text)[1]
    again = re.search(r'data-copy="([A-Z2-7]{32})"', note("錯的驗證碼", m.form("/accounts/2fa/totp/activate/", code="000000")).text)[1]
    steps.append(("輸入錯誤時密鑰不變", {"body": str(secret == again)}))
    note("空的驗證碼", m.form("/accounts/2fa/totp/activate/"))
    page = note("啟用", m.form("/accounts/2fa/totp/activate/", code=totp(secret)))
    codes = re.findall(r"<li>([A-Z2-9]{4}-[A-Z2-9]{4})</li>", page.text)
    steps.append(("復原碼", {"body": str(len(set(codes)))}))
    note("其他裝置已登出", other.get("/api/auth/me"))
    note("啟用後的首頁", m.get("/accounts/2fa/"))
    note("啟用後 me", m.get("/api/auth/me"))
    note("已啟用再啟用", m.get("/accounts/2fa/totp/activate/"))
    note("用密碼確認不行", m.get("/accounts/reauthenticate/?next=/app/"))
    note("要求雙因素", m.json("PUT", "/api/admin/security/", '{"require_admin_mfa":true}'))
    for path in ("/api/users/", "/api/admin/security/", "/api/auth/me", "/api/site/", "/accounts/manage/", "/accounts/2fa/"):
        note(f"沒有雙因素的管理員 {path}", a.get(path))
    for body in ("{}", '{"require_admin_mfa":"q"}', '{"require_admin_mfa":null}', '{"html_run_enabled":"off"}', '{"html_run_enabled":true,"require_admin_mfa":"false"}'):
        note(f"安全設定 {body}", m.json("PUT", "/api/admin/security/", body))
    note("安全設定 POST", m.json("POST", "/api/admin/security/", "{}"))
    note("沒有雙因素不能要求", a.json("PUT", "/api/admin/security/", '{"require_admin_mfa":true}'))
    note("雙因素登出", m.form("/accounts/logout/"))
    m = sign_in("rt-admin2", next="/app/after/")
    note("還沒完成時的 me", m.get("/api/auth/me"))
    note("還沒完成時的登入頁", m.get("/accounts/login/"))
    note("還沒完成時跳到最後", m.get("/accounts/2fa/trust/"))
    note("驗證碼頁", m.get("/accounts/2fa/authenticate/"))
    note("驗證碼 空的", m.form("/accounts/2fa/authenticate/", code=""))
    note("驗證碼 錯的", m.form("/accounts/2fa/authenticate/", code="123"))
    note("復原碼登入", m.form("/accounts/2fa/authenticate/", code=f" {codes[0].lower()} ", trust="on"))
    note("記住這台裝置", m.get("/accounts/2fa/trust/"))
    note("雙因素登入後", m.get("/api/auth/me"))
    note("停用前先確認", m.form("/accounts/2fa/recovery-codes/regenerate/"))
    note("驗證碼確認頁", m.get("/accounts/2fa/reauthenticate/?next=/accounts/2fa/recovery-codes/regenerate/"))
    note("復原碼不能用來確認", m.form("/accounts/2fa/reauthenticate/", code=codes[1], next="/accounts/2fa/recovery-codes/regenerate/"))
    page = note("確認後接著產生", m.form("/accounts/2fa/reauthenticate/", code=totp(secret), next="/accounts/2fa/recovery-codes/regenerate/"))
    fresh = re.findall(r"<li>([A-Z2-9]{4}-[A-Z2-9]{4})</li>", page.text)
    note("重新產生頁", m.get("/accounts/2fa/recovery-codes/regenerate/"))
    note("登出", m.form("/accounts/logout/"))
    m.get("/accounts/login/")
    note("記住的裝置不用驗證碼", m.form("/accounts/login/", login="rt-admin2@example.com", password=WORD))
    stranger = sign_in("rt-admin2")
    note("用過的復原碼", stranger.form("/accounts/2fa/authenticate/", code=codes[0]))
    note("舊的復原碼", stranger.form("/accounts/2fa/authenticate/", code=codes[2]))
    note("用過的驗證碼", stranger.form("/accounts/2fa/authenticate/", code=totp(secret)))
    note("新的復原碼", stranger.form("/accounts/2fa/authenticate/", code=fresh[0].replace("-", "")))
    note("完成", stranger.get("/accounts/2fa/trust/"))
    act("rt-admin2", action="mfa", reason="手機遺失", verified="on")
    note("重設後立刻登出", stranger.get("/api/auth/me"))
    note("重設後記住的裝置", m.get("/api/auth/me"))

    # ---- 停用雙因素
    m = sign_in("rt-admin2")
    note("沒有雙因素的停用頁", m.get("/accounts/2fa/totp/deactivate/"))
    m.form("/accounts/reauthenticate/", password=WORD, next="/app/")
    secret = re.search(r'data-copy="([A-Z2-7]{32})"', m.get("/accounts/2fa/totp/activate/").text)[1]
    page = note("再次啟用", m.form("/accounts/2fa/totp/activate/", code=totp(secret)))
    note("停用頁先確認", m.get("/accounts/2fa/totp/deactivate/"))
    m.form("/accounts/2fa/reauthenticate/", code=totp(secret), next="/app/")
    note("停用頁", m.get("/accounts/2fa/totp/deactivate/"))
    note("停用", m.form("/accounts/2fa/totp/deactivate/"))
    note("停用後的首頁", m.get("/accounts/2fa/"))
    mails_3 = [mail for mail in letters(base) if mail not in mails_2]
    steps += [(f"信件 {n} {mail[1]}", {"body": plain(" | ".join(mail))}) for n, mail in enumerate(mails + mails_2 + mails_3)]
    state = django("state.py")
    steps.append(("資料庫", json.loads(state[state.index("STATE") + 5:].splitlines()[0])))
    return steps


def shared():
    """在一邊登入，另一邊也認得。"""
    wrong = []
    for name, first, second in (("Django 登入 → Rust", DJANGO, RUST), ("Rust 登入 → Django", RUST, DJANGO)):
        b = Browser(first, f"192.0.2.{random.randrange(1, 250)}")
        b.get("/accounts/login/")
        b.form("/accounts/login/", login="rt-editor@example.com", password=WORD, remember="on")
        there = Browser(second, b.address)
        there.cookies = b.cookies
        ok = there.get("/api/auth/me").status == 200 and there.json("PATCH", "/api/auth/me", '{"display_name":"互通"}').status == 200
        ok = ok and there.form("/accounts/logout/").status == 302 and b.get("/api/auth/me").status == 403
        if not ok:
            wrong.append(name)
    return wrong


def site(query):
    return compose("db", "psql", "-U", "hub", "-d", "hub", "-Atc", query).strip()


# 測試會改到網站的安全設定，結束後要還原。
before = site("SELECT format('require_admin_mfa=%L, html_run_enabled=%L, updated_by_id=%L, updated_at=%L', require_admin_mfa, html_run_enabled, updated_by_id, updated_at) FROM documents_sitesettings")
if before:
    atexit.register(site, f"UPDATE documents_sitesettings SET {before}")
results = []
for base in (DJANGO, RUST):
    django("accounts.py")
    clear_mail()
    results.append(scenario(base))
theirs, mine = results
wrong = 0
for (name, expected), (_, got) in zip(theirs, mine):
    for part in expected:
        if expected[part] != got.get(part):
            wrong += 1
            a, b = (json.dumps(x, ensure_ascii=False) if not isinstance(x, str) else x for x in (expected[part], got.get(part)))
            spans = [(a[max(0, i - 25):j + 25], b[max(0, k - 25):l + 25]) for tag, i, j, k, l in difflib.SequenceMatcher(None, a, b, False).get_opcodes() if tag != "equal"]
            if wrong <= int(os.environ.get("SHOW", 25)):
                print(f"✗ {name}：{part}\n    Django …{spans[0][0][:220]}\n    Rust   …{spans[0][1][:220]}")
assert len(theirs) == len(mine), (len(theirs), len(mine))
crossed = shared()
print(f"比對 {len(theirs)} 個步驟，{wrong} 個不同；兩邊互認登入：{'失敗 ' + '、'.join(crossed) if crossed else '相同'}")
sys.exit(bool(wrong or crossed))
