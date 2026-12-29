"""備份頁、維護頁和首次設定時的還原。執行：contract-tests/backups.sh

備份服務沒有執行：測試自己寫入它的紀錄和檔案，只看網頁怎麼回應、排進什麼工作。"""
import base64
import hashlib
import json
import re
import sys

from browser import Browser
from compare_media import Media
from pair import FILES, WORD, both, sql

B, ADMIN = "/api/admin/backups/", "/api/admin/site/"
FULL, AUTO = "full-20261201-120000", ["full-20261211-030000", "full-20261210-030000", "full-20261209-030000", "full-20261208-030000"]
CODE = "ABCDEFGH2345"


class Backups(Media):
    def __init__(self, base):
        super().__init__(base)
        self.who, self.state = "rt-admin", FILES / self.folder / "state"

    def note(self, name, answer):
        # 磁碟和資料庫的大小隨時在變。
        answer.text = re.sub(r'"(free_bytes|need_bytes)": ?\d+', r'"\1": 0', answer.text)
        answer.raw = answer.text.encode()
        cookies = [re.sub(r"=[\w-]{43};|expires=[^;]+;", "=X;", cookie).replace("Max-Age=0; Path=/; SameSite=Lax", "Max-Age=0; Path=/") for cookie in answer.set_cookies if cookie.startswith("hub_")]
        body = super().note(name, answer)
        self.steps[-1] = (self.steps[-1][0], f"{self.steps[-1][1]} {sorted(cookies)}")
        return body

    def tables(self):
        found = super().tables()
        for row, text in enumerate(found["backups_backupjob"]):
            found["backups_backupjob"][row] = re.sub(r'(_hash": )"[^"]+"', r'\1"X"', text)
        return found

    def state_file(self, name, body):
        target = self.state / name
        if body is None:
            target.unlink(missing_ok=True)
        else:
            target.write_text(json.dumps(body, ensure_ascii=False))

    def finish_jobs(self, status="done", error=""):
        self.set(f"UPDATE backups_backupjob SET status = '{status}', error = '{error}', finished_at = now() WHERE status IN ('queued', 'running')")

    def worker(self, ago="0 seconds"):
        self.set(f"UPDATE backups_backupstate SET worker_seen_at = now() - interval '{ago}'")


def records(side):
    side.set("INSERT INTO backups_backupstate (id, used_bytes) VALUES (1, 0) ON CONFLICT DO NOTHING")
    side.set("DELETE FROM backups_backuprecord")
    side.set("DELETE FROM backups_backupjob")
    side.set("DELETE FROM backups_backupschedule")
    names = [(FULL, "full", "admin", "NULL", 3), ("pre-reset-20261130-120000", "pre-reset", "pre_reset", "NULL", None), ("full-20250101-120000", "full", "schedule", "now()", 1)]
    names += [(name, "full", "schedule", "NULL", 5) for name in AUTO]
    for name, kind, source, imported, members in names:
        side.set(f"INSERT INTO backups_backuprecord (name, kind, source, actor, created_at, hub_version, revision, db_bytes, file_count, file_bytes, frees_bytes, mode, members, admins, documents, imported_at, imported_from) "
                 f"VALUES ('{name}', '{kind}', '{source}', '安森', now(), 'v1', 'abcdef0123456', 1, 2, 3, 4, 'link', {members or 'NULL'}, 1, 2, {imported}, 'x.tar')")


def pages(side):
    records(side)
    side.worker("5 minutes")
    for who in ("rt-viewer", "rt-editor", "rt-admin"):
        side.who = who
        for method, path in (("GET", B), ("POST", B), ("PUT", B), ("PUT", B + "schedule/"), ("GET", B + "schedule/"), ("DELETE", B + FULL + "/"), ("GET", B + FULL + "/"), ("DELETE", B + "nope/"), ("DELETE", B + "failures/1/"),
                             ("DELETE", B + "failures/x/"), ("POST", B + FULL + "/restore"), ("POST", B + "nope/restore"), ("GET", ADMIN), ("POST", ADMIN), ("POST", ADMIN + "reset"), ("GET", ADMIN + "reset")):
            side.do(method, path, None if method == "GET" else {})
    side.do("DELETE", B + FULL + "/", {"confirm": FULL})
    side.worker()
    side.do("GET", B)
    side.do("GET", ADMIN)
    side.do("POST", B, {})
    side.do("POST", B, {})
    side.set("UPDATE backups_backupjob SET status = 'running', step = 'dump', started_at = now()")
    side.do("DELETE", B + FULL + "/", {"confirm": FULL})
    side.finish_jobs("failed", "磁碟滿了")
    job = side.do("GET", B)["failures"][0]["id"]
    side.do("DELETE", B + FULL + "/", {"confirm": FULL + " "})
    side.do("DELETE", B + FULL + "/", {"confirm": FULL})
    side.do("DELETE", f"{B}failures/{job}/", {})
    side.do("DELETE", f"{B}failures/{job}/", {})
    side.finish_jobs()


def scheduling(side):
    at = B + "schedule/"
    for body in ({"enabled": True}, {"enabled": True, "every": "day", "time": "4:05"}, {"every": "year", "weekday": 7, "day": 0, "time": "25:00", "keep": 31, "enabled": "x"}, {"weekday": -1, "day": 29, "time": "", "keep": 0},
                 {"weekday": None, "day": "x", "time": None, "keep": 1.5, "every": None, "enabled": None}, {"time": "03:00:00"}, {"time": 3}, {"weekday": "2", "day": "28", "keep": "5", "every": "month"}, {"keep": 2},
                 {"keep": 2, "confirm_prune": AUTO}, {"keep": 2, "confirm_prune": AUTO[2:]}, {"keep": 2}, {"keep": 3, "confirm_prune": "x"}, {"keep": 30}, {"keep": 3, "every": "week"}, {"enabled": False}):
        side.do("PUT", at, body)
    side.set("UPDATE backups_backupschedule SET next_run_at = now(), utc_offset_minutes = 480, last_run_at = now(), last_outcome = 'done', last_name = 'full-x', retry_at = now()")
    side.do("GET", B)
    side.do("PUT", at, {"enabled": True})


def operations(side):
    name = sql(side.database, "SELECT name FROM documents_sitesettings WHERE id = 1").strip()
    for body in ({}, {"confirm": FULL}, {"confirm": FULL, "password": "x"}, {"confirm": "x", "password": WORD}, {"confirm": FULL, "password": WORD}, {"confirm": FULL, "password": WORD}):
        side.do("POST", f"{B}{FULL}/restore", body)
    side.finish_jobs()
    for body in ({}, {"confirm": name}, {"confirm": name, "password": "x"}, {"confirm": name, "password": WORD, "skip_backup": 1}, {"confirm": name, "password": WORD}):
        side.do("POST", ADMIN + "reset", body)
    side.finish_jobs()
    side.do("POST", ADMIN + "reset", {"confirm": name, "password": WORD, "skip_backup": ""})
    side.finish_jobs()
    side.state_file("last-operation.json", {"operation": "restore", "status": "done", "takeover_hash": "祕密", "pass_expires": "x", "backup": FULL, "missing": 0})
    side.do("GET", B)


def maintaining(side):
    visitor = Browser(side.base, "192.0.2.77")

    def look(what):
        for path in ("/", "/articles/", "/api/site/", "/api/public/nav/", "/api/health", "/api/maintenance", "/maintenance/", "/accounts/login/", "/api/nothing"):
            answer = visitor.get(path)
            text = answer.text if path in ("/api/maintenance", "/maintenance/") or answer.status == 503 else ""
            if text.startswith("{"):
                text = json.dumps(json.loads(text), ensure_ascii=False)
            side.steps.append((f"{what} {path}", f"{answer.status} {answer.location} {answer.headers.get('Cache-Control')} {side.plain(re.sub(r'\s+', ' ', text).strip())}"))

    look("平常")
    for who, method in (("rt-viewer", "GET"), ("rt-viewer", "HEAD"), ("rt-viewer", "OPTIONS")):
        answer = side.people[who].ask(method, "/")
        side.steps.append((f"首頁 {method}", f"{answer.status} {answer.location} {answer.headers.get('Cache-Control') if method == 'GET' else ''}"))
    for operation, step in (("restore", None), ("restore", "check"), ("restore", "files"), ("reset", "backup"), ("reset", "migrate"), ("restore", "rollback"), ("other", "x")):
        side.state_file("maintenance.json", {"operation": operation, "step": step, "actor": "安森"})
        look(f"{operation} {step}")
    (side.state / "maintenance.json").write_text("{")
    look("檔案壞了")
    side.state_file("maintenance.json", None)
    side.state_file("last-operation.json", {"operation": "reset", "status": "done", "finished_at": "2026-12-29T03:00:00+08:00"})
    look("剛結束")


def wizard(side):
    """重設之後的首次設定：設定碼或憑證、選備份、接手管理員。"""
    salt = "contractsalt"
    code = base64.b64encode(hashlib.pbkdf2_hmac("sha256", CODE.encode(), salt.encode(), 1000)).decode()
    people = dict(row.split("|") for row in sql(side.database, "SELECT username, id FROM users_user").splitlines())
    side.do("POST", "/api/setup/restore/verify", {})
    side.do("GET", "/api/setup/restore/backups")
    side.do("POST", "/api/setup/restore", {})
    side.do("GET", "/api/setup/takeover")
    side.set(f"UPDATE users_setupstate SET completed_at = NULL, opened_at = now(), code_hash = 'pbkdf2_sha256$1000${salt}${code}'")
    last = {"operation": "reset", "status": "done", "finished_at": "2026-12-29T03:00:00+08:00"}
    side.state_file("last-operation.json", last)
    who = side.people["guest"] = Browser(side.base, "192.0.2.70")
    side.who = "guest"
    who.get("/api/setup/")

    def status():
        side.steps.append(("狀態", json.dumps(json.loads(who.get("/api/setup/").text)["restore"], ensure_ascii=False)))

    status()
    verify = "/api/setup/restore/verify"
    for body in ({}, {"code": "x" * 41}, {"code": "錯的"}, {"code": None}):
        side.do("POST", verify, body)
    side.do("GET", "/api/setup/restore/backups")
    side.do("POST", "/api/setup/restore", {"name": FULL})
    side.do("POST", verify, {"code": "abcd-efgh-2345"})
    status()
    side.do("GET", "/api/setup/restore/backups")
    for body in ({}, {"name": ""}, {"name": "nope"}, {"name": "x" * 65}):
        side.do("POST", "/api/setup/restore", body)
    side.worker("5 minutes")
    side.do("POST", "/api/setup/restore", {"name": FULL})
    side.worker()
    side.do("POST", "/api/setup/restore", {"name": FULL})
    options = json.loads(sql(side.database, "SELECT options FROM backups_backupjob ORDER BY id DESC LIMIT 1"))
    side.finish_jobs()
    # 用重設時的憑證，不用設定碼。
    second = side.people["second"] = Browser(side.base, "192.0.2.71")
    second.get("/api/setup/")
    token = "t" * 43
    hashed = hashlib.sha256(token.encode()).hexdigest()
    second.cookies["hub_setup_pass"] = token
    who, side.who = second, "second"
    for change in ({"pass_expires": "2020-01-01T00:00:00+00:00"}, {"pass_expires": "x"}, {"pass_expires": "2999-01-01T00:00:00+00:00", "status": "failed"}, {"pass_expires": "2999-01-01T00:00:00+00:00"}):
        side.state_file("last-operation.json", {**last, "pass_hash": hashed, **change})
        status()
    side.do("POST", verify, {})
    side.do("POST", verify, {})
    status()
    # 還原之後。
    side.who = "guest"
    takeover = "/api/setup/takeover"
    done = {"operation": "restore", "backup": FULL, "finished_at": "2026-12-29T03:00:00+08:00", "missing": 2, "mfa_cleared": True,
            "takeover_hash": options["takeover_hash"], "takeover_expires": options["takeover_expires"]}
    side.state_file("last-operation.json", {**done, "status": "failed", "error": "壞了", "undone": "rolled_back"})
    side.do("GET", takeover)
    side.do("POST", takeover, {})
    side.state_file("last-operation.json", {**done, "status": "done"})
    side.set("UPDATE users_user SET last_login = NULL WHERE username = 'uitest-admin'")
    side.set("UPDATE users_user SET last_login = '2026-01-01' WHERE username = 'ansonku'")
    side.set("UPDATE users_user SET last_login = '2026-01-02' WHERE username LIKE 'rt-%'")
    side.do("GET", takeover)
    admin = people["rt-admin2"]
    for body in ({}, {"user": "x", "password": "", "reset_mfa": "x"}, {"user": people["rt-editor"], "password": WORD}, {"user": admin, "password": "123"}, {"user": admin, "password": "Another-pass-9264", "reset_mfa": True},
                 {"user": admin, "password": "Another-pass-9264"}):
        side.do("POST", takeover, body)
    side.do("GET", takeover)


if __name__ == "__main__":
    _, _, wrong = both(Backups, pages, scheduling, operations, maintaining, wizard)
    sys.exit(bool(wrong))
