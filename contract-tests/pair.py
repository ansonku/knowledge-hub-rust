"""在兩份相同的資料上做同一套操作，再比對每一步的回應、整個資料庫和所有檔案。環境由 pair.sh 準備。"""
import concurrent.futures
import hashlib
import json
import os
import pathlib
import re
import subprocess

from browser import Browser

HERE = pathlib.Path(__file__).resolve().parent
# 由 pair.sh 設定，各套測試可以同時進行。
RUST, DJANGO = os.environ["RUST_URL"], os.environ["DJANGO_URL"]
SIDES = {DJANGO: ("django", f"km_{os.environ['PAIR']}_django"), RUST: ("rust", f"km_{os.environ['PAIR']}_rust")}
FILES = pathlib.Path(os.environ["FILES"])
ZERO, WORD = "00000000-0000-0000-0000-000000000000", "Rust-test-7391"
UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
# 只有一邊會用到的表。
LATER = {"django_session", "hub_security_cache"}


def sql(database, query):
    command = ["docker", "compose", "exec", "-T", "db", "psql", "-U", "hub", "-d", database, "-v", "ON_ERROR_STOP=1", "-Atc", query]
    done = subprocess.run(command, cwd=HERE.parent, capture_output=True, text=True)
    assert done.returncode == 0, done.stderr
    return done.stdout


class Side:
    """一邊的操作。原本就有的 id 不變；新的 id 依出現順序編號。"""

    def __init__(self, base):
        self.base, (self.folder, self.database) = base, SIDES[base]
        self.steps, self.names, self.sums = [], {}, {}
        self.old = set(re.findall(UUID.pattern + r"|\b[0-9a-f]{64}\b", subprocess.run(["docker", "compose", "exec", "-T", "db", "pg_dump", "-U", "hub", "-d", self.database, "--data-only"],
                                                   cwd=HERE.parent, capture_output=True, text=True, check=True).stdout))
        self.people = {name: self.sign_in(name) for name in ("rt-admin", "rt-editor", "rt-viewer")}
        self.who = "rt-editor"

    def sign_in(self, name):
        browser = Browser(self.base, "192.0.2.9")
        browser.get("/accounts/login/")
        assert browser.form("/accounts/login/", login=f"{name}@example.com", password=WORD).status == 302, name
        return browser

    def plain(self, text):
        text = UUID.sub(lambda m: m[0] if m[0] in self.old or m[0] == ZERO else self.names.setdefault(m[0], f"NEW-{len(self.names)}"), text)
        # 搜尋片段可能從 id 的中間開始；自動編號在交易取消後會跳號。
        text = re.sub(r'"id": \d+', '"id": N', re.sub(r"…[0-9a-f-]{1,35}/", "…/", text))
        # 內容裡有新的 id 時雜湊值會不同，所以新的雜湊值也依出現順序編號；檔案的內容在 stored 裡比。
        text = re.sub(r"\b[0-9a-f]{64}\b", lambda m: m[0] if m[0] in self.old else self.names.setdefault(m[0], f"NEW-{len(self.names)}"), text)
        return re.sub(r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d(:\d\d)?)", "TIME", text)

    def note(self, name, answer):
        kind = (answer.headers.get("Content-Type") or "").split(";")[0]
        text = answer.text
        if kind == "application/json" and answer.raw:
            body = json.loads(answer.raw)
            if isinstance(body, dict) and "linked_documents" in body:
                body["linked_documents"].sort(key=self.plain)
            text = json.dumps(body, ensure_ascii=False)
        elif answer.status >= 400:
            text = "ERROR PAGE" if text else ""
        self.steps.append((f"{self.who} {name}", f"{answer.status} {kind if text else ''} {self.plain(text)}"))
        try:
            return json.loads(answer.raw)
        except ValueError:
            return {}

    def do(self, method, path, body=None):
        raw = body if isinstance(body, str) else "" if body is None else json.dumps(body, ensure_ascii=False)
        return self.note(f"{method} {self.plain(path)[:90]} {self.plain(raw)[:120]!r}", self.people[self.who].json(method, path, raw))

    def send(self, path, name=None, content=b"", kind="application/octet-stream", **fields):
        """multipart 表單。"""
        browser, line = self.people[self.who], "----km-boundary"
        parts = [f'--{line}\r\nContent-Disposition: form-data; name="{key}"\r\n\r\n{one}\r\n'.encode()
                 for key, value in fields.items() for one in (value if isinstance(value, list) else [value])]
        if name is not None:
            parts.append(f'--{line}\r\nContent-Disposition: form-data; name="file"; filename="{name}"\r\nContent-Type: {kind}\r\n\r\n'.encode() + content + b"\r\n")
        answer = browser.ask("POST", path, b"".join(parts) + f"--{line}--\r\n".encode(),
                             {"Content-Type": f"multipart/form-data; boundary={line}", "X-CSRFToken": browser.cookies["csrftoken"]})
        return self.note(f"上傳 {self.plain(path)[:80]} {name!r} {self.plain(str(fields))[:100]}", answer)

    def tables(self):
        """每個表的內容，新的 id 和時間換成固定的字；自動編號的 id 不比。"""
        names = [name for name in sql(self.database, "SELECT tablename FROM pg_tables WHERE schemaname = 'public' ORDER BY 1").split() if name not in LATER]
        found = {name: [] for name in names}
        # 一次讀完，比每個表各連線一次快很多。
        for line in sql(self.database, ";".join(f"SELECT '{name} ' || row_to_json(t) FROM {name} t" for name in names)).split("\n"):
            if line:
                name, _, raw = line.partition(" ")
                row = json.loads(raw)
                if isinstance(row.get("id"), int):
                    row.pop("id")
                for key in ("last_login", "session_version", "password"):
                    row.pop(key, None)
                # 網址的雜湊值兩邊本來就要相同，不必編號。
                key = row.pop("url_key", "")
                found[name].append(self.plain(json.dumps(row, ensure_ascii=False)) + key)
        found = {name: sorted(rows) for name, rows in found.items()}
        return found

    def stored(self):
        root = FILES / self.folder / "documents"
        found, sums = [], dict(row.split("|") for row in sql(self.database, "SELECT path, sha256 FROM documents_version").splitlines())
        for path in root.rglob("*"):
            name = self.plain(str(path.relative_to(root)))
            if name.startswith("."):
                name = re.sub(r"[^/]+$", "*", name)
            what = "folder"
            if path.is_file():
                real, info = str(path.relative_to(root)), path.stat()
                # 大檔案沒有改過就不再算一次。
                key = (info.st_ino, info.st_mtime_ns, info.st_ctime_ns, info.st_size, real)
                if key not in self.sums or info.st_size < 100_000:
                    raw = path.read_bytes()
                    self.sums[key] = hashlib.sha256(self.plain(raw.decode("latin-1")).encode()).hexdigest()[:12], hashlib.sha256(raw).hexdigest()
                what, whole = self.sums[key]
                if real in sums:
                    what += " 雜湊值" + ("正確" if sums.pop(real) == whole else "錯誤")
            found.append(f"{name} {oct(path.stat().st_mode & 0o777)} {what}")
        found += [f"檔案不見了 {self.plain(path)}" for path in sums]
        return sorted(found)


def compare(name, theirs, mine):
    wrong = 0
    for (what, a), (_, b) in zip(theirs, mine):
        if a != b:
            wrong += 1
            at = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
            if wrong <= int(os.environ.get("SHOW", 25)):
                print(f"✗ {name} {what}\n    Django …{a[max(0, at - 100):at + 150]!r}\n    Rust   …{b[max(0, at - 100):at + 150]!r}")
    if len(theirs) != len(mine):
        print(f"✗ {name} 步驟數 {len(mine)}，應為 {len(theirs)}")
        wrong += 1
    return wrong


def differences(name, theirs, mine):
    extra, missing = [x for x in mine if x not in theirs], [x for x in theirs if x not in mine]
    for title, rows in (("Rust 多了", extra), ("Rust 少了", missing)):
        for row in rows[:4]:
            print(f"✗ {name} {title}：{row[:600]}")
    if not extra and not missing and len(theirs) != len(mine):
        print(f"✗ {name} 筆數 {len(mine)}，應為 {len(theirs)}")
        return 1
    return len(extra) + len(missing)


def play(side, scenarios):
    states = []
    for scenario in scenarios:
        scenario(side)
        states.append((scenario.__name__, side.tables(), side.stored()))
    return side.steps, states


def both(kind, *scenarios):
    """兩邊同時做同樣的操作，回傳兩個 Side 和不同的數量。"""
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        theirs, mine = pool.map(kind, (DJANGO, RUST))
        (their_steps, their_states), (my_steps, my_states) = pool.map(lambda side: play(side, scenarios), (theirs, mine))
    wrong = compare("", their_steps, my_steps)
    rows = 0
    for (name, tables, stored), (_, my_tables, my_stored) in zip(their_states, my_states):
        for table in tables:
            rows += len(tables[table])
            wrong += differences(f"{name} 之後的 {table}", tables[table], my_tables[table])
        wrong += differences(f"{name} 之後的檔案", stored, my_stored)
    print(f"操作：比對 {len(their_steps)} 個步驟、{rows} 筆資料、{sum(len(s[2]) for s in their_states)} 個檔案，{wrong} 個不同")
    return theirs, mine, wrong
