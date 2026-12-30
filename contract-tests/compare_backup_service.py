"""備份服務、backup 指令、還原與重設。執行：contract-tests/backup-service.sh [store|service|restore|reset]

兩邊的壓縮程式不同，匯出檔的大小不會一樣；大小以外的內容都要相同，也要能使用對方的備份。"""
import atexit
import gzip
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time

from browser import Browser
from compare_media import Media
from pair import FILES, UUID, WORD, both, sql

B, ADMIN = "/api/admin/backups/", "/api/admin/site/"
NAME = re.compile(r"(?:\b|(?<=\\n))(full|pre-restore|pre-reset)-(\d{8}-\d{6})")
SIZE = re.compile(r"\d+(\.\d+)? (B|KB|MB|GB|TB)\b")


class Service(Media):
    def __init__(self, base):
        super().__init__(base)
        self.who, self.process, self.ended = "rt-admin", None, 0
        self.root, self.state, self.log = (FILES / self.folder / name for name in ("backups", "state", "worker.log"))
        self.log.touch()
        self.stamps = {}
        # 兩邊從完全相同的資料開始，指紋才能直接比。
        self.set("UPDATE users_setupstate SET completed_at = '2026-01-01'")
        self.set("DELETE FROM messaging_telegramlink")
        self.set(self.link())
        self.set("DELETE FROM backups_backupjob")
        self.set("DELETE FROM backups_backupschedule")

    def link(self):
        """每個必填欄位都給空的值。"""
        rows = sql(self.database, "SELECT column_name, data_type FROM information_schema.columns WHERE table_name = 'messaging_telegramlink' AND is_nullable = 'NO' AND is_identity = 'NO'").splitlines()
        given = {"user_id": "id", "chat_id": "5550001"}
        empty = {"character varying": "''", "text": "''", "integer": "0", "smallint": "0", "bigint": "0", "boolean": "true", "jsonb": "'{}'", "timestamp with time zone": "'2026-01-01'"}
        cells = {name: given.get(name) or empty[kind] for name, kind in (row.split("|") for row in rows)}
        return f"INSERT INTO messaging_telegramlink ({', '.join(cells)}) SELECT {', '.join(cells.values())} FROM users_user WHERE username = 'rt-admin'"

    def plain(self, text):
        # 連種類一起編號：兩份不同種類的備份可能在同一秒完成。
        text = NAME.sub(lambda m: f"{m[1]}-T{self.stamps.setdefault(m[0], len(self.stamps))}", text)
        text = re.sub(r'\.trash-\d{8}-\d{6}', ".trash-X", text)
        text = re.sub(r'("(?:db_bytes|frees_bytes|used_bytes|disk_total_bytes|disk_free_bytes|free_bytes|need_bytes)": ?)\d+', r"\1N", text)
        return super().plain(text)

    def tables(self):
        found = super().tables()
        # 每個新網站各自隨機產生，而且是不能使用的密碼；Django 第一次讀取通知設定時會存一筆預設值。
        found["allauth_idp_oidc_client"] = [re.sub(r'"secret": "![^"]+"', '"secret": "!"', row) for row in found["allauth_idp_oidc_client"]]
        found["messaging_notificationsettings"] = [row for row in found["messaging_notificationsettings"] if '"updated_at": null' not in row]
        return found

    def stored(self):
        return [re.sub(r"^(setup-code.txt \S+).*", r"\1", line) for line in super().stored()]

    def say(self, name, text):
        self.steps.append((name, self.plain(text)))

    # ---- 指令和服務

    def setting(self):
        return {**os.environ, "PATH": f"{FILES / 'bin'}:{os.environ['PATH']}", "DATABASE_URL": f"postgres://hub:{os.environ['POSTGRES_PASSWORD']}@127.0.0.1:15433/{self.database}",
                **{key: str(FILES / "rust" / name) for key, name in (("DOCUMENT_STORAGE", "documents"), ("STATE_DIR", "state"), ("MAIL_DIR", "mail"), ("BACKUP_ROOT", "backups"))}}

    @property
    def container(self):
        return f"km-rust-{os.environ['PAIR']}-django"

    def cli(self, *arguments):
        if self.folder == "django":
            done = subprocess.run(["docker", "exec", self.container, "python", "manage.py", "backup", *arguments], capture_output=True, text=True)
        else:
            done = subprocess.run([os.environ["KM_BINARY"], "backup", *arguments], capture_output=True, text=True, env=self.setting())
        shown = SIZE.sub("SIZE", re.sub(r"\d{4}-\d\d-\d\d \d\d:\d\d", "WHEN", done.stdout + done.stderr)) if done.returncode != 2 else ""
        # 欄寬不受大小影響之前先去掉空白的差異。
        self.say(f"backup {' '.join(arguments)}", f"{done.returncode} {re.sub(r' +', ' ', shown)}")
        return done.stdout

    def start(self):
        if self.folder == "django":
            subprocess.run(["docker", "exec", "-d", self.container, "sh", "-c", "echo $$ > /files/pid; exec python manage.py backup_worker >> /files/worker.log 2>&1"], check=True)
        else:
            self.process = subprocess.Popen([os.environ["KM_BINARY"], "backup-worker"], stdout=open(self.log, "a"), stderr=subprocess.STDOUT, env=self.setting())
            atexit.register(self.process.kill)
        self.starts = getattr(self, "starts", 0) + 1
        self.until(lambda: self.log.read_text().count("backup 服務已啟動") == self.starts, "服務啟動")
        self.until(lambda: sql(self.database, "SELECT worker_seen_at > now() - interval '20 seconds' FROM backups_backupstate").strip() == "t", "服務回報")

    def stop(self):
        if self.folder == "django":
            subprocess.run(["docker", "exec", self.container, "sh", "-c", "kill $(cat /files/pid); while kill -0 $(cat /files/pid) 2>/dev/null; do sleep 0.1; done"], check=True)
        else:
            self.process.terminate()
            self.process.wait()

    def until(self, ready, what):
        for _ in range(300):
            if ready():
                return
            time.sleep(0.1)
        raise AssertionError(f"{self.folder} 等不到：{what}\n{self.log.read_text()[-1500:]}")

    def finished(self):
        """等下一件工作結束。"""
        self.ended += 1
        self.until(lambda: len(re.findall(r"^工作 \d+：", self.log.read_text(), re.M)) >= self.ended, f"第 {self.ended} 件工作")

    def held(self):
        found = [path.name for path in self.root.iterdir() if NAME.fullmatch(path.name)]
        return sorted(found, key=lambda name: name[-15:])

    # ---- 磁碟上的結果

    def disk(self, what):
        """每份備份的 manifest 和檔案；空間扣掉匯出檔和 manifest 本身之後要相同。"""
        frees = dict(row.split("|") for row in sql(self.database, "SELECT name, frees_bytes FROM backups_backuprecord").splitlines())
        total = 0
        for name in self.held():
            folder = self.root / name
            try:
                manifest = json.loads((folder / "manifest.json").read_text())
                manifest["database"]
            except (ValueError, KeyError):
                self.say(f"{what} {self.plain(name)}", "manifest 壞了")
                continue
            own = sum(path.stat().st_size for path in (folder / "manifest.json", folder / "db.sql.gz") if path.exists())
            total += own
            manifest["database"]["bytes"] = manifest["database"]["bytes"] == (folder / "db.sql.gz").stat().st_size if (folder / "db.sql.gz").exists() else None
            files = sorted(f"{path.relative_to(folder)} {oct(path.stat().st_mode)} {path.is_file() and (path.stat().st_size, path.stat().st_nlink)}" for path in (folder / "documents").rglob("*"))
            # 新的 id 是隨機的，先依其他部分排好，編號才會一樣。
            files = sorted(self.plain(line) for line in sorted(files, key=lambda line: UUID.sub("", line)))
            top = sorted(f"{path.name} {oct(path.stat().st_mode) if path.is_dir() else ''}" for path in folder.iterdir())
            self.say(f"{what} {self.plain(name)}", f"{oct(folder.stat().st_mode)} 釋出 {int(frees.get(name, own)) - own} {top} {json.dumps(manifest, ensure_ascii=False)} {hashlib.sha256(str(files).encode()).hexdigest()[:10]}")
        used = int(sql(self.database, "SELECT used_bytes FROM backups_backupstate") or 0)
        others = sorted(path.name for path in self.root.iterdir() if not NAME.fullmatch(path.name))
        self.say(f"{what} 合計", f"{used - total} {others}")

    def fake(self, name, like, **changes):
        """用現有的備份做一份指定名稱的；檔案用連結。"""
        shutil.copytree(self.root / like, self.root / name, copy_function=os.link)
        manifest = json.loads((self.root / like / "manifest.json").read_text())
        (self.root / name / "manifest.json").unlink()
        (self.root / name / "manifest.json").write_text(json.dumps({**manifest, "name": name, **changes}, ensure_ascii=False, indent=2) + "\n")
        return self.root / name

    def operation(self, what):
        last = json.loads((self.state / "last-operation.json").read_text())
        for key in [key for key in last if key.startswith(("pass_", "takeover_"))]:
            last[key] = "X"
        mode = oct((self.state / "last-operation.json").stat().st_mode)
        self.say(f"{what} 的結果", f"{mode} {json.dumps(last, ensure_ascii=False)} {(self.state / 'maintenance.json').exists()}")


# ---- 指令和服務 ------------------------------------------------------------------------------

def commands(side):
    for arguments in (["list"], ["space"], ["info", "nope"], ["info", "full-20200101-000000"], ["check", "../x"], ["delete", "full-20200101-000000"], ["adopt", "x"], ["nope"], ["create", "--source", "admin"], ["info"]):
        side.cli(*arguments)
    side.cli("create")
    name = side.held()[-1]
    side.steps.append(("指紋", json.loads((side.root / name / "manifest.json").read_text())["fingerprint"][:16] + " 相同"))
    time.sleep(1.2)  # 名稱只記到秒，同一秒的兩份分不出先後
    side.cli("create", "--source", "pre_restore", "--protect", name)
    side.disk("建立後")
    for arguments in (["list"], ["info", name], ["check", name]):
        side.cli(*arguments)


def damaged(side):
    like = side.held()[0]
    for day, change in enumerate(("匯出檔壞了", "不是 gzip", "沒有匯出檔", "多一個檔案", "比較新", "manifest 壞了", "格式不同", "匯入的"), 1):
        name = f"full-2020010{day}-000000"
        folder = side.fake(name, like)
        dump, manifest = folder / "db.sql.gz", json.loads((folder / "manifest.json").read_text())
        if change == "匯出檔壞了":
            dump.unlink()
            dump.write_bytes((side.root / like / "db.sql.gz").read_bytes()[:-9])
        elif change == "不是 gzip":
            dump.unlink()
            dump.write_bytes(b"x")
            manifest["database"]["sha256"] = hashlib.sha256(b"x").hexdigest()
        elif change == "沒有匯出檔":
            dump.unlink()
        elif change == "多一個檔案":
            (folder / "documents/extra").write_text("12345")
        elif change == "比較新":
            manifest["migrations"] += ["users.9999_future", "app.0001_initial"]
        (folder / "manifest.json").write_text({"manifest 壞了": "{", "格式不同": '{"format": 2}'}.get(change) or json.dumps(manifest, ensure_ascii=False))
        side.cli("check", name)
        if change in ("匯入的", "manifest 壞了"):
            side.cli("adopt", name, "--file", "/home/x/備份 1.tar")
        side.cli("info", name)
    side.cli("list")
    side.disk("壞掉的")
    side.cli("delete", "full-20200101-000000")


def retention(side):
    """手動 7 份、自動 3 份，分開計算；匯入的不算。"""
    like = side.held()[-1]
    for path in side.held():
        if path.startswith("full-2020"):
            shutil.rmtree(side.root / path)
    for day in range(1, 10):
        side.fake(f"full-2021010{day}-000000", like, source="schedule" if day % 3 == 0 else "admin", kind="full")
    side.fake("full-20210101-000001", like, source="admin", kind="full")
    side.cli("adopt", "full-20210101-000001")
    side.cli("create", "--protect", "full-20210101-000000")
    side.disk("清掉舊的之後")
    side.cli("list")


def service(side):
    side.cli("create")
    like = side.held()[-1]
    for day in (3, 5, 6, 7, 8):
        side.fake(f"full-2021010{day}-000000", like, source="schedule" if day % 3 == 0 else "admin")
    (side.root / "full-20220101-000000.part").mkdir()
    side.set("INSERT INTO backups_backupjob (kind, status, step, source, name, error, options, created_at) VALUES ('create', 'running', 'dump', 'admin', 'full-20210108-000000', '', '{}', '2026-01-01'), ('create', 'running', 'dump', 'schedule', 'full-20220101-000000', '', '{}', '2026-01-02')")
    side.start()
    side.disk("啟動後")
    side.do("GET", B)
    side.do("POST", B, {})
    side.finished()
    side.do("GET", B)
    side.do("DELETE", B + "full-20210105-000000/", {"confirm": "full-20210105-000000"})
    side.finished()
    # 排隊之後才被刪掉的備份。
    side.set("INSERT INTO backups_backupjob (kind, status, step, source, name, error, options, created_at, requested_by_id) SELECT 'delete', 'queued', 'queued', 'admin', 'full-20210105-000000', '', '{}', now(), id FROM users_user WHERE username = 'rt-admin'")
    side.finished()
    side.do("GET", B)


def automatic(side):
    row = "SELECT every, last_outcome, retries, retry_at IS NULL, next_run_at, handled_until > now() - interval '1 minute', utc_offset_minutes, prune_now FROM backups_backupschedule"
    for body in ({"enabled": True, "every": "month", "day": 5, "time": "04:30"}, {"every": "week", "weekday": 2}, {"every": "day", "keep": 1, "confirm_prune": side.do("PUT", B + "schedule/", {"keep": 1}).get("prune")}):
        side.do("PUT", B + "schedule/", body)
        side.until(lambda: sql(side.database, "SELECT next_run_at IS NOT NULL AND NOT prune_now FROM backups_backupschedule").strip() == "t", "排程")
        side.steps.append(("排程", sql(side.database, row)))
    side.disk("減少份數後")
    side.do("PATCH", "/api/site/", {"name": "先改一下", "tagline": ""})
    past = "UPDATE backups_backupschedule SET handled_until = now() - interval '3 days', last_outcome = ''"
    side.set(past)
    side.finished()
    side.until(lambda: sql(side.database, "SELECT last_outcome FROM backups_backupschedule").strip() == "done", "備份完成")
    side.set(past)
    side.until(lambda: sql(side.database, "SELECT last_outcome FROM backups_backupschedule").strip() == "unchanged", "沒有變動")
    side.do("GET", B)
    side.do("PATCH", "/api/site/", {"name": "再改一下", "tagline": ""})
    side.root.chmod(0o500)
    side.set(past)
    side.finished()
    side.until(lambda: sql(side.database, "SELECT last_outcome FROM backups_backupschedule").strip() == "failed", "備份失敗")
    side.do("GET", B)
    side.steps.append(("失敗後", sql(side.database, row.replace("retry_at IS NULL", "retry_at > now() + interval '55 minutes'"))))
    side.root.chmod(0o755)
    side.set("UPDATE backups_backupschedule SET retry_at = now()")
    side.finished()
    side.until(lambda: sql(side.database, "SELECT last_outcome FROM backups_backupschedule").strip() == "done", "再試一次")
    side.steps.append(("再試一次", sql(side.database, row)))
    side.do("GET", B)
    side.disk("自動備份")
    side.stop()


# ---- 還原與重設 ------------------------------------------------------------------------------

def signed_in(side):
    for name in ("rt-admin", "rt-editor", "rt-viewer"):
        side.people[name] = side.sign_in(name)


def changed(side, title):
    side.who = "rt-editor"
    side.send("/api/documents/", "新.md", f"# {title}\n內容".encode(), title=title)
    side.who = "rt-admin"
    side.do("PATCH", "/api/site/", {"name": title, "tagline": ""})


def restoring(side):
    side.start()
    side.cli("create")
    name = side.held()[-1]
    changed(side, "還原後要消失")
    side.do("POST", f"{B}{name}/restore", {"confirm": name, "password": WORD})
    side.finished()
    side.operation("還原")
    side.do("GET", B)
    signed_in(side)
    side.do("GET", B)
    side.disk("還原後")


def rolling_back(side):
    """匯入到一半失敗，要換回原本的狀態；檢查沒過的完全不動。"""
    like = side.held()[0]
    changed(side, "換回後要留著")
    folder = side.fake("full-20230101-000000", like)
    raw = gzip.compress(gzip.decompress((folder / "db.sql.gz").read_bytes()) + b"\nSELECT nope;\n")
    (folder / "db.sql.gz").unlink()
    (folder / "db.sql.gz").write_bytes(raw)
    manifest = json.loads((folder / "manifest.json").read_text())
    manifest["database"] = {"file": "db.sql.gz", "bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()}
    (folder / "manifest.json").write_text(json.dumps(manifest))
    shutil.copytree(folder, side.root / "full-20230102-000000", copy_function=os.link)
    (side.root / "full-20230102-000000/db.sql.gz").unlink()
    manifest["migrations"].append("users.9999_future")
    newer = side.fake("full-20230103-000000", like)
    (newer / "manifest.json").write_text(json.dumps({**manifest, "database": json.loads((side.root / like / "manifest.json").read_text())["database"]}))
    side.cli("list")
    for name in ("full-20230101-000000", "full-20230102-000000", "full-20230103-000000"):
        side.do("POST", f"{B}{name}/restore", {"confirm": name, "password": WORD})
        side.finished()
        side.operation(name)
        signed_in(side)
        side.do("GET", "/api/site/")
    side.do("GET", B)
    side.disk("換回後")


def older(side):
    """備份來自較舊的版本：還原之後要更新到現在的結構。"""
    side.start()
    side.cli("create")
    name, raw = "full-20230201-000000", (FILES / "old.sql.gz").read_bytes()
    folder = side.fake(name, side.held()[-1], migrations=(FILES / "old.migrations").read_text().split(),
                       database={"file": "db.sql.gz", "bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()})
    (folder / "db.sql.gz").unlink()
    (folder / "db.sql.gz").write_bytes(raw)
    side.cli("list")
    side.cli("check", name)
    side.do("POST", f"{B}{name}/restore", {"confirm": name, "password": WORD})
    side.finished()
    side.operation("還原較舊的備份")
    signed_in(side)
    for path in ("/api/site/", "/api/documents/", "/api/categories/", "/api/articles/", "/api/admin/comments/"):
        side.do("GET", path)
    changed(side, "還原之後照常使用")


def interrupted(side):
    """服務在還原或重設到一半時停止。"""
    pre = side.held()[-1]
    side.stop()
    for step, before in ((None, None), ("backup", None), ("files", pre)):
        changed(side, f"中斷在 {step}")
        (side.state / "maintenance.json").write_text(json.dumps({"operation": "restore", "step": step, "backup": "full-20230101-000000", "pre": before, "actor": "安森", "started_at": "2026-12-29T10:00:00+08:00"}))
        side.start()
        side.operation(f"中斷在 {step}")
        signed_in(side)
        side.do("GET", "/api/site/")
        if step != "files":
            side.stop()


def resetting(side):
    side.start()
    name = sql(side.database, "SELECT name FROM documents_sitesettings").strip()
    # 別的主機的密鑰加密的驗證器。
    side.set("INSERT INTO mfa_authenticator (type, data, created_at, last_used_at, user_id) SELECT 'totp', '{\"secret\": \"gAAAA-not-ours\"}', '2026-01-01', NULL, id FROM users_user WHERE username = 'rt-viewer'")
    side.do("POST", ADMIN + "reset", {"confirm": name, "password": WORD})
    side.finished()
    side.operation("重設")
    side.disk("重設後")
    side.steps.append(("狀態", re.sub(r'"code_file":"[^"]*"|"window_seconds":\d+|"about":.*', "", json.dumps(json.loads(side.people["rt-admin"].get("/api/setup/").text)["restore"], ensure_ascii=False).replace("true", "T"))[:60]))
    # 只看新網站的內容，不看設定碼。
    side.set("UPDATE users_setupstate SET code_hash = '', opened_at = '2026-01-01'")


def wizard(side):
    """用剛才重設時的憑證還原，再接手管理員。"""
    side.do("POST", "/api/setup/restore/verify", {})
    backup = side.do("GET", "/api/setup/restore/backups")["backups"][0]["name"]
    side.do("POST", "/api/setup/restore", {"name": backup})
    side.finished()
    side.operation("首次設定的還原")
    admin = next(row for row in side.do("GET", "/api/setup/takeover")["admins"] if row["username"] == "rt-admin")
    side.do("POST", "/api/setup/takeover", {"user": admin["id"], "password": WORD})
    signed_in(side)
    side.do("GET", B)
    side.disk("接手後")


def emptied(side):
    """不備份就重設，做到一半中斷：做完它。"""
    side.stop()
    (side.state / "maintenance.json").write_text(json.dumps({"operation": "reset", "step": "database", "backup": "", "pre": None, "actor": "安森"}))
    side.start()
    side.operation("中斷的重設")
    side.disk("清空後")
    side.set("UPDATE users_setupstate SET code_hash = '', opened_at = '2026-01-01'")
    side.stop()


def exchanged(theirs, mine):
    """用對方建立的備份還原：Django 的給 Rust，Rust 的給 Django。"""
    wrong = 0
    for giver, taker in ((theirs, mine), (mine, theirs)):
        name = next(name for name in giver.held() if name.startswith("pre-reset"))
        target = taker.root / "full-20240101-000000"
        shutil.copytree(giver.root / name, target)
        taker.steps.clear()
        taker.cli("adopt", target.name, "--file", "x.tar")
        taker.cli("check", target.name)
        taker.set(f"INSERT INTO backups_backupjob (kind, status, step, source, name, error, options, created_at) VALUES ('restore', 'queued', 'queued', 'admin', '{target.name}', '', '{{}}', now())")
        taker.start()
        taker.finished()
        taker.stop()
        last = json.loads((taker.state / "last-operation.json").read_text())
        good = [step[1][0] for step in taker.steps] == ["0", "0"] and last["status"] == "done" and last["missing"] == 0
        wrong += not good
        print(f"{'✓' if good else '✗'} {taker.folder} 用 {giver.folder} 的備份還原：{last['status']} {last.get('error', '')}")
        json.dumps(sorted(taker.tables()))
    wrong += (theirs.tables(), theirs.stored()) != (mine.tables(), mine.stored()) and check_contents(theirs, mine)
    return wrong


def check_contents(theirs, mine):
    """交換之後，兩邊除了備份和設定的紀錄以外都要相同。"""
    a, b, wrong = theirs.tables(), mine.tables(), 0
    for table in a:
        if not table.startswith(("backups_", "messaging_", "users_auditlog", "users_setupstate")) and a[table] != b[table]:
            wrong += 1
            print(f"✗ 交換備份之後 {table} 不同：{[x for x in b[table] if x not in a[table]][:1]}")
    return wrong


if __name__ == "__main__":
    if sys.argv[1] == "store":
        _, _, wrong = both(Service, commands, damaged, retention)
    elif sys.argv[1] == "service":
        _, _, wrong = both(Service, service, automatic)
    elif sys.argv[1] == "restore":
        _, _, wrong = both(Service, restoring, rolling_back, interrupted)
    elif sys.argv[1] == "older":
        _, _, wrong = both(Service, older)
    else:
        theirs, mine, wrong = both(Service, resetting, wizard, emptied)
        wrong += exchanged(theirs, mine)
    sys.exit(bool(wrong))
