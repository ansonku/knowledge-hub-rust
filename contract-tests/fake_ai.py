"""假的 ai 服務，只給測試用。執行：fake_ai.py 位址 埠

網址的第一段是哪一邊（django 或 rust），各有各的狀態。/control/哪一邊 用 POST 改狀態、GET 讀出收到的呼叫。
faces 以圖片的大小（寬x高）決定找到哪些臉，兩邊送來的 JPEG 就算像素不完全相同也得到相同的結果。
mode：ok、missing（沒有模型）、gone（不回應就斷線）、busy（503）、bad（圖片無法讀取）。"""
import io
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from PIL import Image

MODEL = {"detector": "buffalo_l/det_10g", "recognizer": "buffalo_l/w600k_r50"}
lock, state = threading.Lock(), {}


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send(self, status, body):
        raw = json.dumps(body, ensure_ascii=False).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def answer(self, body):
        _, side, *rest = self.path.split("/")
        path = "/".join(rest)
        if side == "control":
            with lock:
                mine = state.setdefault(rest[0], {"mode": "ok", "faces": {}, "calls": []})
                if self.command == "POST":
                    mine.update(json.loads(body))
                return self.send(200, mine["calls"])
        with lock:
            mine = state.setdefault(side, {"mode": "ok", "faces": {}, "calls": []})
            mode = mine["mode"]
            if mode == "gone":
                return None
            kind = self.headers.get("Content-Type")
            if path == "health":
                return self.send(200, {"status": "ok", "models": {"buffalo_l": {"downloaded": mode != "missing", "loaded": True}}, "memory_bytes": 450_000_000})
            if path == "models":
                return self.send(200, {"default": "buffalo_l", "models": [{"name": "other"}, {"name": "buffalo_l", "title": "測試模型", "license": "", "downloaded": True, "download": {"state": "idle", "received": 0, "total": 0, "error": ""}}]})
            if path == "models/buffalo_l/download":
                mine["calls"].append(f"download {kind} {len(body)}")
                return self.send(404, {"error": "unknown_model"}) if mode == "bad" else self.send(202, {"state": "downloading"})
            if path == "face/analyze?model=buffalo_l":
                with Image.open(io.BytesIO(body)) as image:
                    size = f"{image.width}x{image.height}"
                    mine["calls"].append(f"analyze {kind} {image.format} {image.mode} {size}")
                if mode == "missing":
                    return self.send(409, {"error": "model_missing"})
                if mode == "busy":
                    return self.send(503, {"error": "busy"})
                if mode == "bad":
                    return self.send(422, {"error": "bad_image", "detail": "ai 看不懂"})
                return self.send(200, {"model": MODEL, "width": image.width, "height": image.height, "faces": mine["faces"].get(size, [])})
        return self.send(404, {"error": "not_found"})

    def do_GET(self):
        self.answer(b"")

    def do_POST(self):
        self.answer(self.rfile.read(int(self.headers.get("Content-Length") or 0)))


ThreadingHTTPServer((sys.argv[1], int(sys.argv[2])), Handler).serve_forever()
