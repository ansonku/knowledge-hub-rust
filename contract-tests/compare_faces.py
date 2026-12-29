"""人臉辨識的操作。執行：contract-tests/faces.sh

平均向量的加法順序不同，最後一位小數可能不一樣，所以另外比相似度；其他欄位都要相同。"""
import atexit
import base64
import concurrent.futures
import json
import math
import os
import random
import re
import struct
import subprocess
import sys
import time
import urllib.request

from PIL import Image

from compare_media import Media, pixels, save, scene
from pair import DJANGO, FILES, RUST, WORD, both, sql

F, A = "/api/faces/", "/api/admin/faces/"
RANDOM = random.Random(7)


def unit(vector):
    size = math.sqrt(sum(x * x for x in vector))
    return [x / size for x in vector]


BASES = {name: unit([RANDOM.gauss(0, 1) for _ in range(512)]) for name in ("mom", "dad", "kid", "twin", "stranger")}
BASES["twin"] = unit([a * 0.8 + b * 0.2 for a, b in zip(BASES["kid"], BASES["twin"])])


def found(name, box=(0.1, 0.1, 0.3, 0.4), size=120.0, score=0.9, blur=200.0, yaw=5.0, noise=0.35):
    vector = unit([x + RANDOM.gauss(0, 1) * noise / math.sqrt(512) for x in BASES[name]])
    return {"box": list(box), "landmarks": [[0.2, 0.25]] * 5, "score": score, "quality": {"size": size, "blur": blur, "yaw": yaw},
            "embedding": base64.b64encode(struct.pack("<512f", *vector)).decode()}


# 圖片送到 ai 服務時的大小 → 找到的臉。兩邊用同一份。
RIGHT = (0.6, 0.1, 0.3, 0.4)
SEEN = {
    "320x240": [found("mom"), found("dad", RIGHT)], "321x240": [found("mom"), found("kid", RIGHT)], "322x240": [found("dad")],
    "323x240": [found("mom", size=20.4), found("mom", RIGHT, score=0.5), found("mom", (0.1, 0.6, 0.2, 0.3), blur=3.0), found("mom", (0.6, 0.6, 0.2, 0.3), yaw=-70.0)],
    "324x240": [found("twin")], "325x240": [], "326x240": [found("stranger"), found("kid", RIGHT)],
    "1600x500": [found("mom", size=30.0)], "300x200": [found("dad", (0.0, 0.0, 0.05, 0.9)), found("kid", (0.9, 0.8, 0.3, 0.4))],
}


class Faces(Media):
    def __init__(self, base):
        super().__init__(base)
        self.who, self.process, self.vectors = "rt-admin", None, []
        self.ai(mode="ok", faces=SEEN)
        self.set("UPDATE documents_sitesettings SET require_admin_mfa = false")

    def ai(self, **state):
        if "AI_CONTROL" not in os.environ:
            return None
        request = urllib.request.Request(f"{os.environ['AI_CONTROL']}/control/{self.folder}", data=json.dumps(state).encode() if state else None)
        with urllib.request.urlopen(request, timeout=10) as answer:
            return json.loads(answer.read())

    def note(self, name, answer):
        if (answer.headers.get("Content-Type") or "").startswith("application/json"):
            text = re.sub(r'"(average_ms|remaining_seconds)": ?\d+', r'"\1": 1', answer.text)
            text = re.sub(r'("ai_detail": ?)"[^"]+"', r'\1"DETAIL"', re.sub("無法讀取圖片：[^\"]+", "無法讀取圖片", text))
            # 檔案大小、磁碟和資料庫大小由編碼器和環境決定。
            answer.text = re.sub(r'"(images_bytes|counted_bytes|database_bytes|free_bytes)": ?\d+', r'"\1": 1', text)
        return super().note(name, answer)

    # ---- faces 服務

    def start(self):
        self.set("INSERT INTO faces_faceservicestate (id, ai_state, ai_detail, ai_loaded) VALUES (1, '', '', false) ON CONFLICT (id) DO UPDATE SET ai_state = '', seen_at = NULL")
        if self.folder == "django":
            subprocess.run(["docker", "exec", "-d", self.container, "sh", "-c", "echo $$ > /files/pid; exec python manage.py faces >> /files/faces.log 2>&1"], check=True)
        else:
            setting = {**os.environ, "DATABASE_URL": f"postgres://hub:{os.environ['POSTGRES_PASSWORD']}@127.0.0.1:15433/{self.database}", "DOCUMENT_STORAGE": str(FILES / "rust/documents")}
            self.process = subprocess.Popen([os.environ["KM_BINARY"], "faces"], stdout=open(FILES / "rust/faces.log", "a"), stderr=subprocess.STDOUT, env=setting)
            atexit.register(self.process.kill)

    @property
    def container(self):
        return f"km-rust-{os.environ['PAIR']}-django"

    def stop(self):
        if self.folder == "django":
            subprocess.run(["docker", "exec", self.container, "sh", "-c", "kill -9 $(cat /files/pid)"], check=True)
        else:
            self.process.kill()
            self.process.wait()

    def until(self, what, condition, seconds=40):
        for _ in range(seconds * 5):
            if sql(self.database, f"SELECT {condition}").strip() == "t":
                return
            time.sleep(0.2)
        self.steps.append((what, "等太久"))

    IDLE = """NOT EXISTS (SELECT 1 FROM faces_facejob WHERE status = 'pending') AND NOT EXISTS (SELECT 1 FROM faces_imagefacestate WHERE status = 'retry' AND next_attempt_at <= now())
        AND NOT EXISTS (SELECT 1 FROM documents_documentimage i JOIN documents_document d ON d.id = i.document_id WHERE d.presentation <> 'mistakes' AND NOT EXISTS (SELECT 1 FROM faces_imagefacestate s WHERE s.image_id = i.id))"""

    def work(self, name, until=None):
        """執行服務，直到沒有要做的事；記下送出了什麼，以及每張圖片和每張臉的結果。"""
        self.start()
        self.until(name, until or f"(SELECT ai_state = 'ok' FROM faces_faceservicestate) AND {self.IDLE}")
        self.stop()
        self.steps.append((f"{name} 呼叫", str(self.ai())))
        self.ai(calls=[])
        self.look_at(name)

    def renew(self):
        self.set("DELETE FROM faces_imagefacestate")
        self.start()
        self.until("真的 ai 服務", f"(SELECT ai_state = 'ok' FROM faces_faceservicestate) AND {self.IDLE}", 240)
        self.stop()
        assert not self.steps, self.steps

    def look_at(self, name):
        state = "SELECT ai_state, ai_memory_bytes, ai_loaded, (ai_detail <> ''), seen_at IS NOT NULL FROM faces_faceservicestate"
        pictures = """SELECT i.width, i.height, s.status, s.package, s.attempts, regexp_replace(s.error, '：.*', ''), s.duration_ms IS NOT NULL,
            round(extract(epoch FROM s.next_attempt_at - s.processed_at) / 60) FROM faces_imagefacestate s JOIN documents_documentimage i ON i.id = s.image_id ORDER BY i.created_at DESC, i.id LIMIT 20"""
        faces = "SELECT id, x, y, width, height, score, size, blur, yaw, usable, state, person_id, suggested_person_id, suggested_score, second_score FROM faces_face ORDER BY id"
        self.steps += [(f"{name} {what}", sql(self.database, query)) for what, query in (("狀態", state), ("圖片", pictures), ("臉", faces))]

    def tables(self):
        found = super().tables()
        self.vectors.append({row.split("|")[0]: struct.unpack("<512f", bytes.fromhex(row.split("|")[1]))
                             for row in sql(self.database, "SELECT id, encode(centroid, 'hex') FROM faces_person WHERE centroid IS NOT NULL").split()})
        strip = lambda row, pattern: re.sub(pattern, "", row)  # noqa: E731
        found["faces_person"] = [strip(row, r'"centroid": "[^"]*", ') for row in found["faces_person"]]
        found["faces_imagefacestate"] = [strip(row, r'"(duration_ms": \d+|error": "[^"]*")') for row in found["faces_imagefacestate"]]
        found["faces_faceservicestate"] = [strip(row, r'"ai_detail": "[^"]*"') for row in found["faces_faceservicestate"]]
        return {name: sorted(rows) for name, rows in found.items()}

    def album(self, title):
        return self.do("POST", "/api/documents/new/", {"title": title, "content": "# x"}).get("id")

    def add(self, document, size, format="PNG"):
        width, height = (int(side) for side in size.split("x"))
        return self.send(f"/api/documents/{document}/images/", f"a.{format.lower()}", save(scene((width, height)), format)).get("id")

    def faces_in(self, image):
        return [int(pk) for pk in sql(self.database, f"SELECT id FROM faces_face WHERE image_id = '{image}' ORDER BY id").split()]


# ---- 人物頁面和操作 --------------------------------------------------------------------------

READ = ["status/", "people/", "people/?hidden=1", "people/?hidden=2", "unnamed/", "unnamed/?offset=5&limit=3", "unnamed/?limit=0", "unnamed/?offset=-3&limit=99999", "unnamed/?limit=x", "unnamed/?offset=", "unnamed/?offset=1.0",
        "unnamed/?offset=99999999999999999999999", "together/", "together/?people=7", "together/?people=7,8", "together/?people=7,8&limit=2&offset=1", "together/?people=7,x", "together/?people=7,,%208,", "together/?people=7,7",
        "together/?people=7,99999999999999999999999", "jobs/1/", "jobs/99999999999999999999/", "faces/", "people/99999999999999999999/", "people/5/"]
ONE = ["", "photos/", "photos/?limit=2&offset=1", "photos/?with=8", "photos/?with=7,8", "photos/?with=x", "photos/?with=99", "faces/", "faces/?state=confirmed", "faces/?state=confirmed&limit=2&offset=1", "faces/?state=x", "faces/?limit=x", "similar/", "merge/"]


def views(side, more=()):
    for path in READ:
        side.do("GET", F + path)
    for person in sql(side.database, "SELECT id FROM faces_person ORDER BY id").split():
        for path in ONE:
            side.do("GET", f"{F}people/{person}/{path}")


def reading(side):
    views(side)
    faces = sql(side.database, "SELECT id FROM faces_face ORDER BY id").split()
    for face in faces:
        side.look(f"{F}faces/{face}/crop/")
    side.look(f"{F}faces/{faces[0]}/crop/")
    side.look(f"{F}faces/1/crop/"), side.look(f"{F}faces/99999999999999999999/crop/")
    for who in ("rt-editor", "rt-viewer", "訪客"):
        for path in (F + "status/", F + "people/", F + "people/7/", F + "unnamed/", F + "together/?people=7,8", F + "jobs/1/", f"{F}faces/{faces[0]}/crop/", A):
            side.look(path, who=who)
    for who in ("rt-editor", "rt-viewer"):
        side.who = who
        for method, path in (("POST", F + "faces/"), ("PATCH", F + "people/7/"), ("DELETE", F + "people/7/"), ("POST", F + "people/7/merge/"), ("POST", F + "people/7/similar/"), ("PUT", A), ("DELETE", A), ("POST", A + "download/"), ("POST", A + "reprocess/")):
            side.do(method, path, {})
    side.who = "rt-admin"
    # 丟進垃圾桶的文件，圖片都不算。
    side.set("UPDATE documents_document SET is_trashed = true WHERE id = (SELECT i.document_id FROM faces_face f JOIN documents_documentimage i ON i.id = f.image_id WHERE f.person_id = 8 ORDER BY f.id LIMIT 1)")
    views(side)
    side.look(f"{F}faces/" + sql(side.database, "SELECT f.id FROM faces_face f JOIN documents_documentimage i ON i.id = f.image_id JOIN documents_document d ON d.id = i.document_id WHERE d.is_trashed ORDER BY f.id LIMIT 1").strip() + "/crop/")
    side.set("UPDATE documents_document SET is_trashed = false WHERE is_trashed AND id IN (SELECT i.document_id FROM faces_face f JOIN documents_documentimage i ON i.id = f.image_id WHERE f.person_id = 8)")


def acting(side):
    act = lambda **body: side.do("POST", F + "faces/", body)  # noqa: E731
    faces = [int(pk) for pk in sql(side.database, "SELECT id FROM faces_face WHERE state = 'unnamed' ORDER BY usable DESC, id").split()]
    for body in ({}, {"action": "x", "faces": [faces[0]]}, {"action": "name"}, {"action": "name", "faces": []}, {"action": "name", "faces": "x"}, {"action": "name", "faces": [1.5, "a", None, True]}, {"action": "ignore", "faces": [1]},
                 {"action": "ignore", "faces": [99999999999999999999]}, {"action": "ignore", "faces": list(range(501))}, {"action": "confirm", "faces": [faces[0]]}, {"action": "confirm", "faces": [faces[0]], "person": 99}, {"action": "reject", "faces": [faces[0]], "person": None},
                 {"action": "name", "faces": [faces[0]]}, {"action": "name", "faces": [faces[0]], "name": "  "}, {"action": "name", "faces": [faces[0]], "name": "字" * 61}, {"action": "name", "faces": [faces[0]], "name": "字" * 201}, {"action": "name", "faces": [faces[0]], "name": None},
                 {"action": "name", "faces": [faces[0], 1], "name": "不會留下"}, {"action": "name", "faces": [faces[0]], "person": 99}, "[]", "{x"):
        side.do("POST", F + "faces/", body)
    act(action="name", faces=faces[:3], name="  王　 小明 ")
    act(action="name", faces=[faces[3], faces[3], str(faces[4])], name="王 小明")
    act(action="name", faces=[faces[5]], name="阿姨", person=0)
    act(action="name", faces=[faces[6]], name="用不到", person=8)
    person = int(sql(side.database, "SELECT id FROM faces_person WHERE name = '王 小明'"))
    aunt = int(sql(side.database, "SELECT id FROM faces_person WHERE name = '阿姨'"))
    # 換成別人、不是、移出、忽略。
    act(action="confirm", faces=[faces[0], faces[7]], person=aunt)
    act(action="reject", faces=[faces[1], faces[8]], person=person)
    act(action="reject", faces=[faces[1]], person=person)
    act(action="confirm", faces=[faces[1]], person=person)
    act(action="unassign", faces=[faces[2], faces[9]])
    act(action="ignore", faces=[faces[3], faces[10], faces[11]])
    act(action="unignore", faces=[faces[3], faces[12]])
    views(side)
    at = f"{F}people/{person}/"
    for body in ({}, {"name": ""}, {"name": " 阿姨 "}, {"name": "字" * 60}, {"name": "字" * 201}, {"name": None}, {"name": 5}, {"name": "王 小明"}, {"hidden": True}, {"hidden": "x"}, {"hidden": None}, {"cover": None}, {"cover": "x"}, {"cover": 1}, {"cover": faces[2]},
                 {"cover": faces[4]}, {"name": "改了", "cover": faces[2]}, {"name": "王 小明", "hidden": False, "cover": str(faces[1])}, "[]"):
        side.do("PATCH", at, body)
    # 移出的正好是封面。
    act(action="unassign", faces=[faces[1]])
    side.do("GET", at)
    # 找出更多。
    for body in ({"threshold": 0.1}, {"threshold": 0.95}, {"threshold": "x"}, {"threshold": None}, {"threshold": []}, {"threshold": ""}):
        side.do("POST", at + "similar/", body)
    jobs = [side.do("POST", f"{F}people/8/similar/", body)["id"] for body in ({}, {"threshold": 0.2}, {"threshold": "0.35"})]
    side.do("POST", f"{F}people/8/similar/", {"threshold": True})
    act(action="reject", faces=[faces[13]], person=8)
    side.do("GET", f"{F}jobs/{jobs[0]}/")
    side.work("建議與工作")
    views(side)
    for job in jobs:
        side.do("GET", f"{F}jobs/{job}/")
    act(action="unassign", faces=[int(pk) for pk in sql(side.database, f"SELECT id FROM faces_face WHERE person_id = {aunt}").split()])
    side.do("POST", f"{F}people/{aunt}/similar/", {})
    # 合併和刪除。
    act(action="reject", faces=[faces[14]], person=aunt), act(action="reject", faces=[faces[14]], person=8), act(action="reject", faces=[faces[15]], person=aunt)
    act(action="confirm", faces=[faces[16], faces[17]], person=aunt)
    for body in ({}, {"into": aunt}, {"into": 99}, {"into": None}):
        side.do("POST", f"{F}people/{aunt}/merge/", body)
    side.do("POST", f"{F}people/99/merge/", {"into": 8})
    side.do("POST", f"{F}people/{aunt}/merge/", {"into": "8"})
    side.do("DELETE", f"{F}people/7/"), side.do("DELETE", f"{F}people/7/"), side.do("DELETE", at)
    side.do("GET", f"{F}jobs/{jobs[1]}/")
    views(side)
    side.work("合併之後")


# ---- 處理圖片 --------------------------------------------------------------------------------

def settings(side):
    side.do("GET", A)
    for body in ({}, {"threshold": 0.2}, {"threshold": 0.9}, {"threshold": "x", "margin": -1, "min_size": 19}, {"margin": 0.3, "min_size": 401}, {"min_size": 50.5}, {"min_size": None}, {"enabled": None}, {"enabled": "x", "paused": 3}, {"threshold": None}, {"threshold": "0.45"},
                 {"threshold": 0.45}, {"paused": True}, {"paused": False, "margin": 0.1}, {"min_size": 400}, {"min_size": 60, "threshold": 0.5, "margin": 0.05}, {"enabled": True}, "[]", {"unknown": 1}):
        side.do("PUT", A, body)
        side.look_at(str(body))
    side.do("PUT", A, {"enabled": False, "min_size": 50})
    side.do("PUT", A, {"enabled": True})
    side.do("POST", A + "download/")
    side.do("GET", A + "download/"), side.do("PATCH", A, {}), side.do("GET", A + "reprocess/")
    for mode in ("bad", "gone"):
        side.do("PUT", A, {"enabled": False})
        side.ai(mode=mode)
        side.do("POST", A + "download/")
        side.do("PUT", A, {"enabled": True})
        side.do("GET", A)
    side.ai(mode="ok")
    for body in ({"scope": "x"}, {"scope": None}, {"scope": ""}, {"scope": ["all"]}, {"scope": "failed"}, {}):
        side.do("POST", A + "reprocess/", body)
    side.steps.append(("設定 呼叫", str(side.ai())))
    side.ai(calls=[])


def processing(side):
    book = side.album("相簿")
    for size in ("320x240", "325x240", "323x240"):
        side.add(book, size)
    side.work("第一批")
    first = side.pick("320x240")
    # 命名之後，新的照片會建議是誰；雙胞胎太像，差距不夠就不建議。
    side.do("POST", F + "faces/", {"action": "name", "faces": first[:1], "name": "媽媽"})
    side.do("POST", F + "faces/", {"action": "name", "faces": first[1:], "name": "爸爸"})
    for size in ("321x240", "322x240"):
        side.add(book, size, "JPEG")
    side.send(f"/api/documents/{book}/images/", "b.png", save(scene((3200, 1000)), "PNG"))
    side.send(f"/api/documents/{book}/images/", "c.gif", save(scene((300, 200)).quantize(64), "GIF", save_all=True, append_images=[scene((300, 200)).rotate(180).quantize(64)], duration=100))
    side.work("第二批")
    kid = side.pick("321x240")[1]
    side.do("POST", F + "faces/", {"action": "name", "faces": [kid], "name": "孩子"})
    side.add(book, "324x240"), side.add(book, "326x240")
    side.work("第三批")
    side.do("PUT", A, {"margin": 0.2})
    twin = side.pick("324x240")
    side.do("POST", F + "faces/", {"action": "name", "faces": twin, "name": "雙胞胎"})
    side.work("差距")
    side.do("PUT", A, {"margin": 0.05})
    views(side)
    for face in sql(side.database, "SELECT f.id FROM faces_face f JOIN documents_documentimage i ON i.id = f.image_id WHERE i.created_at > now() - interval '1 hour' ORDER BY f.id").split():
        side.look(f"{F}faces/{face}/crop/")
    # 錯題本的照片不看；服務執行中文件被刪除的圖片不留。
    exam = side.do("POST", "/api/mistakes/books/", {"title": "考卷"})["id"]
    side.send(f"/api/mistakes/books/{exam}/items/", "a.png", save(scene((327, 240)), "PNG"))
    side.work("錯題本")
    # 再看一次：同一個位置的臉沿用，已命名的留著，沒有命名又找不到的刪掉。
    mom = side.pick("321x240")[0]
    side.do("POST", F + "faces/", {"action": "reject", "faces": [mom], "person": int(sql(side.database, "SELECT id FROM faces_person WHERE name = '媽媽'"))})
    side.ai(faces={**SEEN, **AGAIN})
    side.set("DELETE FROM faces_imagefacestate WHERE image_id IN (SELECT id FROM documents_documentimage WHERE width < 400 AND created_at > now() - interval '1 hour')")
    side.work("再看一次")
    side.do("GET", A), side.do("GET", F + "people/")


AGAIN = {
    "320x240": [found("mom", (0.12, 0.1, 0.3, 0.4)), found("stranger", (0.6, 0.6, 0.3, 0.3))], "321x240": [found("mom", (0.1, 0.12, 0.3, 0.4)), found("kid", (0.61, 0.1, 0.3, 0.4))],
    "323x240": [found("dad")], "322x240": [found("dad", (0.1, 0.1, 0.3, 0.41)), found("dad", (0.1, 0.1, 0.29, 0.4))],
}


def failing(side):
    book = side.album("失敗")
    root = FILES / side.folder / "documents/images" / book
    gone, broken = side.add(book, "340x240"), side.add(book, "341x240")
    (root / f"{gone}.png").unlink()
    (root / f"{broken}.png").write_bytes(b"\x89PNG\r\n\x1a\nnothing")
    side.work("檔案有問題")
    (root / f"{broken}.png").write_bytes(save(scene((341, 240)), "PNG"))
    side.do("GET", A)
    side.add(book, "342x240")
    for mode in ("missing", "gone"):
        side.ai(mode=mode)
        side.work(mode, "ai_state <> '' FROM faces_faceservicestate")
        side.do("GET", "/api/admin/system/")
        side.do("GET", A)
    side.ai(mode="bad")
    side.work("無法讀取")
    side.add(book, "343x240")
    side.ai(mode="busy")
    for time_ in range(4):
        side.work(f"重試 {time_}")
        side.set("UPDATE faces_imagefacestate SET next_attempt_at = now() - interval '1 second' WHERE status = 'retry'")
    side.do("GET", A)
    side.ai(mode="ok")
    side.add(book, "344x240")
    side.do("PUT", A, {"paused": True})
    side.do("POST", F + "people/8/similar/", {})
    side.work("暫停", "ai_state <> '' FROM faces_faceservicestate")
    side.do("PUT", A, {"paused": False})
    side.do("POST", F + "people/8/similar/", {})
    side.do("PUT", A, {"enabled": False})
    side.do("GET", F + "status/"), side.do("GET", "/api/admin/system/")
    side.work("關閉", "ai_state <> '' FROM faces_faceservicestate")
    side.do("PUT", A, {"enabled": True})
    side.do("POST", A + "reprocess/", {"scope": "failed"})
    side.work("重試失敗的")


def living(side):
    """服務一直執行時，管理員的改動會反映在建議裡。"""
    side.start()
    side.until("啟動", f"(SELECT ai_state = 'ok' FROM faces_faceservicestate) AND {side.IDLE}")
    stranger = sql(side.database, "SELECT f.id FROM faces_face f WHERE f.state = 'suggested' ORDER BY f.id LIMIT 1").strip()
    person = int(sql(side.database, "SELECT id FROM faces_person WHERE name = '爸爸'"))
    side.do("POST", F + "faces/", {"action": "reject", "faces": [stranger], "person": int(sql(side.database, f"SELECT suggested_person_id FROM faces_face WHERE id = {stranger}"))})
    side.do("DELETE", f"{F}people/{person}/")
    side.do("POST", f"{F}people/8/similar/", {"threshold": 0.3})
    side.until("執行中", side.IDLE)
    side.look_at("刪除人物之後")
    # 全部重新處理。
    side.do("POST", A + "reprocess/", {"scope": "all"})
    side.until("全部重新處理", side.IDLE)
    side.stop()
    side.look_at("全部重新處理")
    side.do("DELETE", A, {}), side.do("DELETE", A, {"password": "wrong"})
    side.do("GET", A)
    side.do("DELETE", A, {"password": WORD})
    views(side)


def pick(side, size):
    width, height = size.split("x")
    return side.faces_in(sql(side.database, f"SELECT id FROM documents_documentimage WHERE width = {width} AND height = {height} ORDER BY created_at DESC LIMIT 1").strip())


Faces.pick = pick


def centroids(theirs, mine):
    """每一段之後兩邊的平均向量：每個數字都要非常接近。"""
    wrong = sum(a.keys() != b.keys() or any(max(abs(x - y) for x, y in zip(a[pk], b[pk])) > 1e-6 for pk in a) for a, b in zip(theirs.vectors, mine.vectors))
    print(f"平均向量：比對 {sum(map(len, theirs.vectors))} 個，{wrong} 段不同")
    return wrong


def real(theirs, mine):
    """兩邊用真的 ai 服務重新看過所有圖片。縮圖和 JPEG 的編碼不同，所以位置和向量只要非常接近，人物和建議要相同。"""
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        list(pool.map(lambda side: side.renew(), (theirs, mine)))
    rows = [[row.split("|") for row in sql(side.database, """SELECT image_id, usable, state, person_id, suggested_person_id, x, y, width, height, size, encode(embedding, 'hex')
        FROM faces_face ORDER BY image_id, x, y""").splitlines()] for side in (theirs, mine)]
    states = [sql(side.database, "SELECT image_id, status, error FROM faces_imagefacestate ORDER BY image_id") for side in (theirs, mine)]
    wrong, far, least = int(states[0] != states[1]) + abs(len(rows[0]) - len(rows[1])), 0, 1
    for a, b in zip(*rows):
        far = max([far, *(abs(float(x) - float(y)) for x, y in zip(a[5:9], b[5:9]))])
        one, two = (struct.unpack("<512f", bytes.fromhex(row[10])) for row in (a, b))
        same = sum(x * y for x, y in zip(one, two))
        least = min(least, same) if a[1] == "t" else least
        # 太小或太模糊的臉不參加比對，幾個像素的差別就會讓向量改變較多。
        if a[:5] != b[:5] or same < (0.98 if a[1] == "t" else 0.9):
            wrong += 1
            print(f"✗ Django {a[:10]}\n  Rust   {b[:10]} 相似度 {same:.4f}")
    print(f"真的 ai 服務：{states[0].count(chr(10))} 張圖片、{len(rows[0])} 張臉，位置最多差 {far:.4f}，清楚的臉向量相似度最低 {least:.4f}，{wrong} 個不同")
    return wrong


if __name__ == "__main__":
    if sys.argv[1] == "real":
        sys.exit(bool(real(Faces(DJANGO), Faces(RUST))))
    PARTS = {"people": (reading, acting), "service": (settings, processing, failing, living)}
    theirs, mine, wrong = both(Faces, *PARTS[sys.argv[1]])
    sys.exit(bool(wrong + centroids(theirs, mine) + pixels(theirs, mine, 1.5)))
