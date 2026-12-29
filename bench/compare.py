"""依序啟動每一種後端，量同樣的請求。由 bench/run.sh 執行。"""
import collections
import io
import json
import os
import pathlib
import random
import statistics
import subprocess
import sys
import time
import urllib.request

from PIL import Image

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1] / "contract-tests"))
from browser import Browser  # noqa: E402

FILES, SECONDS, ROUNDS = os.environ["FILES"], os.environ.get("SECONDS_EACH", "4"), int(os.environ.get("ROUNDS", 3))
PORT = 18140
# 「保留連線」是把 CONN_MAX_AGE 改成 60；Django 版目前沒有設定，每個請求都重新連線資料庫。
KINDS = ["Django 1", "Django 5", "Django 5 保留連線", "Rust"]


def sql(query):
    return subprocess.run(["docker", "exec", "km-bench-db", "psql", "-U", "hub", "-d", "hub", "-Atc", query], capture_output=True, text=True, check=True).stdout.strip()


def pages():
    article = sql("SELECT p.document_id FROM documents_articlepublication p JOIN documents_document d ON d.id = p.document_id WHERE NOT d.is_trashed ORDER BY length(p.search_text) DESC LIMIT 1")
    document = sql("SELECT document_id FROM documents_version GROUP BY 1 ORDER BY count(*) DESC, 1 LIMIT 1")
    return [("健康檢查", "/api/health"), ("公開文章列表", "/api/public/articles/"), ("公開搜尋", "/api/public/articles/?q=%E7%9A%84"), ("公開文章內容", f"/api/public/articles/{article}/"),
            ("公開站導覽", "/api/public/nav/"), ("登入者資料", "/api/auth/me"), ("文件列表", "/api/documents/"), ("一份文件", f"/api/documents/{document}/"), ("管理中心備份頁", "/api/admin/backups/")]


class Backend:
    def __init__(self, kind):
        self.kind, self.process, self.base = kind, None, f"http://127.0.0.1:{PORT}"
        shared = {"DOCUMENT_STORAGE": f"{FILES}/documents", "STATE_DIR": f"{FILES}/state", "PUBLIC_ORIGIN": "http://localhost:18080", "MAIL_DIR": f"{FILES}/mail"}
        began = time.monotonic()
        if kind == "Rust":
            env = {**os.environ, **shared, "DATABASE_URL": f"postgres://hub:{os.environ['POSTGRES_PASSWORD']}@127.0.0.1:5432/hub", "LISTEN": f"127.0.0.1:{PORT}"}
            self.process = subprocess.Popen(["taskset", "-c", "0,1", os.environ["BINARY"]], env=env, stdout=subprocess.DEVNULL, stderr=open(f"{FILES}/rust.log", "a"))
        else:
            if "保留連線" in kind:
                shared |= {"DJANGO_SETTINGS_MODULE": "bench_settings", "PYTHONPATH": f"{FILES}/settings"}
            options = [part for name, value in shared.items() for part in ("-e", f"{name}={value}")]
            subprocess.run(["docker", "run", "-d", "--name", "km-bench-django", "--network", "host", "--cpuset-cpus", "0,1", "--user", f"{os.getuid()}:{os.getgid()}", "-v", f"{FILES}:{FILES}", "--tmpfs", "/tmp/hub-mail:mode=1777",
                            *options, "-e", "POSTGRES_HOST=127.0.0.1", "-e", "POSTGRES_DB=hub", "-e", "POSTGRES_USER=hub", "-e", "POSTGRES_PASSWORD", "-e", "DJANGO_SECRET_KEY", "km-backend",
                            "gunicorn", "hub.wsgi:application", "--bind", f"127.0.0.1:{PORT}", "--timeout", "300", "--workers", kind.split()[1]], check=True, stdout=subprocess.DEVNULL)
        for _ in range(2000):
            try:
                urllib.request.urlopen(self.base + "/api/health", timeout=5).close()
                break
            except OSError:
                time.sleep(0.01)
        else:
            raise SystemExit(f"{kind} 沒有啟動")
        self.started = time.monotonic() - began

    def memory(self):
        """所有程序實際占用的記憶體（PSS，共用的部分只算一次），MB。"""
        if self.process:
            pids = [self.process.pid]
        else:
            pids = subprocess.run(["docker", "top", "km-bench-django", "-eo", "pid"], capture_output=True, text=True, check=True).stdout.split()[1:]
        total = 0
        for pid in pids:
            total += int(next(line for line in open(f"/proc/{pid}/smaps_rollup") if line.startswith("Pss:")).split()[1])
        return total / 1024

    def close(self):
        if self.process:
            self.process.terminate()
            self.process.wait()
        else:
            subprocess.run(["docker", "rm", "-f", "km-bench-django"], check=True, stdout=subprocess.DEVNULL)


def load(path, people, cookie, seconds=SECONDS):
    done = subprocess.run(["taskset", "-c", "2,3", f"{FILES}/load", f"127.0.0.1:{PORT}", path, str(people), seconds, cookie], capture_output=True, text=True, check=True)
    names = ("done", "failed", "rate", "mean", "p50", "p95", "p99", "size")
    return dict(zip(names, map(float, done.stdout.split())))


def picture(seed):
    """手機照片的大小，每張內容不同。"""
    noise = random.Random(seed)
    small = Image.frombytes("RGB", (200, 150), noise.randbytes(200 * 150 * 3))
    out = io.BytesIO()
    small.resize((4000, 3000), Image.Resampling.BICUBIC).save(out, "JPEG", quality=88)
    return out.getvalue()


def upload(browser, path, name, content, kind, **fields):
    line = "----km-bench"
    parts = [f'--{line}\r\nContent-Disposition: form-data; name="{key}"\r\n\r\n{value}\r\n'.encode() for key, value in fields.items()]
    parts.append(f'--{line}\r\nContent-Disposition: form-data; name="file"; filename="{name}"\r\nContent-Type: {kind}\r\n\r\n'.encode() + content + b"\r\n")
    began = time.perf_counter()
    answer = browser.ask("POST", path, b"".join(parts) + f"--{line}--\r\n".encode(), {"Content-Type": f"multipart/form-data; boundary={line}", "X-CSRFToken": browser.cookies["csrftoken"]})
    took = (time.perf_counter() - began) * 1000
    assert answer.status in (200, 201), (answer.status, answer.text[:300])
    return took, json.loads(answer.text)


def main():
    rows, facts, targets = collections.defaultdict(list), collections.defaultdict(list), pages()
    count, first = 0, Backend("Rust")
    browser = Browser(first.base, "192.0.2.9")
    browser.get("/accounts/login/")
    assert browser.form("/accounts/login/", login="rt-admin@example.com", password="Rust-test-7391").status == 302
    first.close()
    cookie = f"sessionid={browser.cookies['sessionid']}"
    for round_ in range(ROUNDS):
        # 每一輪換順序，先後的影響才會平均。
        for kind in KINDS[round_ % 4:] + KINDS[:round_ % 4]:
            backend = Backend(kind)
            facts[kind, "啟動（秒）"].append(backend.started)
            for name, path in targets:
                load(path, 8, cookie, "0.4")
            facts[kind, "暖機後記憶體（MB）"].append(backend.memory())
            for name, path in targets:
                for people in (1, 16):
                    rows[name, people, kind].append(load(path, people, cookie))
            facts[kind, "壓力後記憶體（MB）"].append(backend.memory())
            browser.base = backend.base
            texts, images = [], []
            for _ in range(8):
                count += 1
                took, document = upload(browser, "/api/documents/", f"{count}.md", f"# 第 {count} 份\n".encode() + "內容 ".encode() * 3000, "text/markdown", title=f"速度 {count}")
                texts.append(took)
            for _ in range(4):
                count += 1
                images.append(upload(browser, f"/api/documents/{document['id']}/images/", "a.jpg", picture(count), "image/jpeg")[0])
            facts[kind, "上傳文件（ms）"].append(statistics.median(texts))
            facts[kind, "上傳 1200 萬像素照片（ms）"].append(statistics.median(images))
            facts[kind, "上傳照片後記憶體（MB）"].append(backend.memory())
            backend.close()
            # 每一種都要量同樣的文件列表，所以收掉剛才上傳的。
            sql("UPDATE documents_document SET is_trashed = true, trashed_at = now() WHERE title LIKE '速度 %'")
            print(f"第 {round_ + 1} 輪 {kind} 完成", file=sys.stderr, flush=True)
    report = {"rows": [{"page": name, "people": people, "kind": kind, "runs": runs} for (name, people, kind), runs in rows.items()],
              "facts": [{"kind": kind, "what": what, "runs": runs} for (kind, what), runs in facts.items()]}
    if os.environ.get("OUT"):
        pathlib.Path(os.environ["OUT"]).write_text(json.dumps(report, ensure_ascii=False, indent=1))
    middle = lambda runs, key: statistics.median(run[key] for run in runs)  # noqa: E731
    for people, key, title in ((16, "rate", "同時 16 個：每秒請求數"), (16, "p95", "同時 16 個：p95 毫秒"), (1, "p50", "一次 1 個：p50 毫秒")):
        print(f"\n{title}\n項目 | {' | '.join(KINDS)}")
        for name, _ in targets:
            print(f"{name} | " + " | ".join(f"{middle(rows[name, people, kind], key):.1f}" for kind in KINDS))
    print()
    for what in dict.fromkeys(what for _, what in facts):
        print(f"{what} | " + " | ".join(f"{statistics.median(facts[kind, what]):.2f}" for kind in KINDS))
    print("\n檢查")
    for name, _ in targets:
        sizes = {kind: sorted({int(run["size"]) for people in (1, 16) for run in rows[name, people, kind]}) for kind in KINDS}
        failed = {kind: int(sum(run["failed"] for people in (1, 16) for run in rows[name, people, kind])) for kind in KINDS}
        rates = [run["rate"] for kind in KINDS for run in rows[name, 16, kind]]
        spread = {kind: f"{(max(r) - min(r)) / statistics.median(r):.0%}" for kind in KINDS for r in [[run["rate"] for run in rows[name, 16, kind]]]}
        print(f"{name}：大小 {sizes} 失敗 {failed} 各輪差距 {spread} 共 {len(rates)} 次")


main()
