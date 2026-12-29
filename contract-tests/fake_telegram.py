"""假的 Telegram Bot API，只給測試用。執行：fake_telegram.py 位址 埠

token 決定結果：開頭 111 是 bot_one、222 是 bot_two、333 沒有名稱、401 拒絕、500 出錯、600 不是 JSON。
/control 可以放進要給 bot 的訊息（updates）、檔案（files）和要失敗的方法（fail），也可以讀出收到的呼叫。"""
import json
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

NAMES = {"111": "bot_one", "222": "bot_two", "333": ""}
lock = threading.Lock()
state = {}


def fresh():
    return {"calls": [], "updates": [], "files": {}, "fail": {}, "next": 1}


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send(self, status, body, kind="application/json"):
        raw = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        _, kind, *rest = self.path.split("/")
        with lock:
            if kind == "control":
                return self.send(200, state.get(rest[0], fresh())["calls"])
            token = rest[0][3:]
            content = state.setdefault(token, fresh())["files"].get("/".join(rest[1:]))
        if content is None:
            return self.send(404, {"ok": False})
        self.send(200, bytes.fromhex(content), "application/octet-stream")

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
        parts = self.path.strip("/").split("/")
        if parts[0] == "control":
            with lock:
                mine = state.setdefault(parts[1], fresh())
                if body.get("reset"):
                    mine.update(fresh())
                if body.get("clear"):
                    mine["calls"] = []
                for update in body.get("updates", []):
                    mine["updates"].append({"update_id": mine["next"], **update})
                    mine["next"] += 1
                mine["files"].update(body.get("files", {}))
                mine["fail"].update(body.get("fail", {}))
            return self.send(200, {})
        token, method = parts[0][3:], parts[1]
        with lock:
            mine = state.setdefault(token, fresh())
            if method not in ("getUpdates", "getMe"):
                mine["calls"].append([method, body])
            failure = mine["fail"].get(method)
            if isinstance(failure, list):
                failure = failure.pop(0) if failure else None
        if token.startswith("600"):
            return self.send(200, b"<html>", "text/html")
        if token.startswith("401"):
            return self.send(401, {"ok": False, "error_code": 401, "description": "Unauthorized"})
        if token.startswith("500"):
            return self.send(500, {"ok": False, "error_code": 500, "description": "Internal <x>"})
        if failure:
            status, description, retry = failure
            return self.send(status, {"ok": False, "error_code": status, "description": description, "parameters": {"retry_after": retry} if retry else {}})
        if method == "getMe":
            result = {"id": int(token.split(":")[0]), "is_bot": True, "username": NAMES.get(token[:3], "")}
        elif method == "getUpdates":
            until = time.time() + min(body.get("timeout", 0), 0.3)
            while True:
                with lock:
                    result = [one for one in mine["updates"] if one["update_id"] >= body.get("offset", 0)]
                if result or time.time() > until:
                    break
                time.sleep(0.05)
        elif method == "getFile":
            result = {"file_id": body["file_id"], "file_path": f"photos/{body['file_id']}"}
        else:
            result = {"message_id": 1}
        self.send(200, {"ok": True, "result": result})


if __name__ == "__main__":
    ThreadingHTTPServer((sys.argv[1], int(sys.argv[2])), Handler).serve_forever()
