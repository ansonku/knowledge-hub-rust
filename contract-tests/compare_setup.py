"""首次設定：在兩個空的資料庫分別測試 Django 和 Rust，每一步的結果都要相同。執行：contract-tests/setup.sh"""
import difflib
import json
import os
import re
import subprocess
import sys

from browser import Browser

HERE = os.path.dirname(os.path.abspath(__file__))
SIDES = {"Django": (os.environ["DJANGO_SETUP_URL"], "km_setup_django"), "Rust": (os.environ["RUST_SETUP_URL"], "km_setup_rust")}


def compose(*command):
    return subprocess.run(["docker", "compose", "exec", "-T", *command], cwd=os.path.join(HERE, ".."), capture_output=True, text=True, check=True).stdout


def sql(database, query):
    assert database.startswith("km_setup_")
    return compose("db", "psql", "-U", "hub", "-d", database, "-At", "-v", "ON_ERROR_STOP=1", "-c", query)


def plain(text):
    # Django 在這一層把中文寫成 \\uXXXX，解析後的內容才是要比對的。
    if text.startswith("{") and "setup_required" in text:
        text = json.dumps(json.loads(text), ensure_ascii=False)
    text = re.sub(r'(csrf_token":|csrfmiddlewaretoken" value=)"\w+"', r'\1"TOKEN"', text)
    text = re.sub(r"[0-9a-f]{8}-[0-9a-f-]{27}", "UUID", text)
    text = re.sub(r'"code_file":"[^"]*/', '"code_file":"', text)
    text = re.sub(r'"window_seconds":3[56]\d\d', '"window_seconds":"約一小時"', text)
    # 磁碟的剩餘空間隨時在變；有沒有 SMTP 是執行環境的設定。
    text = re.sub(r'"(total_bytes|free_bytes)":\d+', r'"\1":N', text)
    text = re.sub(r"in \d+ seconds", "in N seconds", text)
    text = re.sub(r"\d{4}-\d\d-\d\dT[\d:.]+Z", "TIME", text)
    return re.sub(r"\s+", " ", re.sub(r">\s+<", "><", text)).strip()


def scenario(name):
    base, database = SIDES[name]
    steps = []

    def note(step, answer):
        retry = answer.headers.get("Retry-After")
        cookies = sorted(c.split("=")[0] for c in answer.set_cookies)
        steps.append((step, [answer.status, answer.location, retry and int(retry) > 590, cookies, plain(answer.text)]))
        return answer

    a = Browser(base, "192.0.2.10")
    for path in ("/", "/articles/", "/accounts/login/", "/api/auth/me", "/api/site/", "/api/articles/", "/api/health", "/nothing", "/api/nothing", "/api/setup/"):
        note(f"設定前 {path}", a.get(path))
    note("沒有許可就完成", a.json("POST", "/api/setup/complete", "{}"))
    note("沒有 token", a.ask("POST", "/api/setup/verify", "{}", {"Content-Type": "application/json"}))
    note("開始", a.json("POST", "/api/setup/verify", "{}"))
    note("開始後的狀態", a.get("/api/setup/"))

    # 超過一小時：需要設定碼
    sql(database, "UPDATE users_setupstate SET opened_at = now() - interval '2 hours'")
    b = Browser(base, "192.0.2.11")
    note("超過時限的狀態", b.get("/api/setup/"))
    for n, body in enumerate(["{}", '{"code":"AAAA-BBBB-CCCC"}', '{"code":5}', '{"code":"%s"}' % ("x" * 41), '{"code":null}', '{"code":"x"}', '{"code":"y"}', '{"code":"z"}']):
        note(f"設定碼 {n}", b.json("POST", "/api/setup/verify", body))
    code = os.environ[f"{name.upper()}_CODE"]
    note("鎖住後用正確的也不行", b.json("POST", "/api/setup/verify", json.dumps({"code": code})))
    c = Browser(base, "192.0.2.12")
    c.get("/api/setup/")
    note("正確的設定碼", c.json("POST", "/api/setup/verify", json.dumps({"code": f" {code.lower()} "})))
    note("輸入設定碼後的狀態", c.get("/api/setup/"))

    good = {"terms_version": 1, "admin": {"display_name": "管理員", "username": "boss", "email": "Boss@Example.com", "password": "Rust-test-7391"},
            "site": {"name": "我的網站", "tagline": "", "storage_limit_gb": 20}}

    def changed(**parts):
        return json.dumps({**good, **{k: ({**good[k], **v} if isinstance(v, dict) and isinstance(good.get(k), dict) else v) for k, v in parts.items()}})

    bad = ["{}", "[]", "{", '{"admin":5,"site":5,"terms_version":"x"}', '{"admin":{},"site":{},"terms_version":true}', '{"admin":null,"site":null,"terms_version":null}',
           changed(terms_version=2), changed(terms_version="0"), changed(admin={"username": "a b"}), changed(admin={"username": "x" * 151, "display_name": " ", "email": "x"}),
           changed(admin={"password": "12345678"}), changed(admin={"password": "boss@example.com"}), changed(admin={"password": "short"}), changed(admin={"password": 12345}),
           changed(admin={"email": "a" * 250 + "@example.com"}), changed(site={"name": "", "tagline": "x" * 161, "storage_limit_gb": 0}),
           changed(site={"name": "x" * 61, "storage_limit_gb": 1000001}), changed(site={"name": None, "storage_limit_gb": "a"}), changed(site={"storage_limit_gb": 1.5}),
           changed(admin={"display_name": "a\u0000"})]
    for body in bad:
        note(f"完成 {body[:90]}", c.json("POST", "/api/setup/complete", body))
    note("完成", c.json("POST", "/api/setup/complete", json.dumps(good)))
    note("完成後已登入", c.get("/api/auth/me"))
    note("管理員要先開雙因素", c.get("/api/users/"))
    for path in ("/api/setup/", "/api/site/", "/accounts/login/", "/api/auth/me"):
        note(f"完成後 {path}", Browser(base, "192.0.2.13").get(path))
    note("不能再設定一次", c.json("POST", "/api/setup/complete", json.dumps(good)))
    note("不能再開始", c.json("POST", "/api/setup/verify", "{}"))
    for table, columns in (("users_user", "username, email, display_name, role, is_active, pending_activation, is_staff, is_superuser, session_version, last_login IS NOT NULL, first_name, last_name"),
                           ("account_emailaddress", "email, verified, \"primary\""), ("users_auditlog", "action, metadata, actor_id = target_id"),
                           ("users_setupstate", "id, code_hash, completed_at IS NOT NULL, opened_at IS NOT NULL"),
                           ("documents_sitesettings", "(to_jsonb(s) - 'updated_at' - 'updated_by_id')::text")):
        steps.append((f"資料表 {table}", sql(database, f"SELECT {columns} FROM {table} s ORDER BY 1, 2" if "," in columns and "to_jsonb" not in columns else f"SELECT {columns} FROM {table} s")))
    return steps


theirs, mine = scenario("Django"), scenario("Rust")
wrong = 0
for (step, expected), (_, got) in zip(theirs, mine):
    if expected != got:
        wrong += 1
        a, b = json.dumps(expected, ensure_ascii=False), json.dumps(got, ensure_ascii=False)
        spans = [(i, j, k, l) for tag, i, j, k, l in difflib.SequenceMatcher(None, a, b, False).get_opcodes() if tag != "equal"]
        i, _, k, _ = spans[0]
        print(f"✗ {step}\n    Django …{a[max(0, i - 40):i + 160]}\n    Rust   …{b[max(0, k - 40):k + 160]}")
print(f"首次設定：比對 {len(theirs)} 個步驟，{wrong} 個不同")
sys.exit(bool(wrong))
