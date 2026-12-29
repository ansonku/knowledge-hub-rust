"""假的 Google 換權杖端點。代碼裡就寫著要檢查什麼、回什麼，所以不用記住任何狀態。"""
import base64
import hashlib
import http.server
import json
import urllib.parse


class Google(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        raw = self.rfile.read(int(self.headers["Content-Length"])).decode()
        form = dict(urllib.parse.parse_qsl(raw, keep_blank_values=True))
        order = json.loads(base64.urlsafe_b64decode(form["code"]))
        challenge = base64.urlsafe_b64encode(hashlib.sha256(form.get("code_verifier", "").encode()).digest()).decode().rstrip("=")
        good = (sorted(form) == ["client_id", "client_secret", "code", "code_verifier", "grant_type", "redirect_uri"]
                and form["client_id"] == "test-client" and form["client_secret"] == "test-secret" and form["grant_type"] == "authorization_code"
                and form["redirect_uri"] == order["redirect_uri"] and challenge == order["challenge"])
        status, body = (order["status"], order["body"]) if good else (400, json.dumps({"error": "invalid_request"}))
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body.encode())))
        self.end_headers()
        self.wfile.write(body.encode())

    def log_message(self, *_):
        pass


http.server.ThreadingHTTPServer(("0.0.0.0", 8000), Google).serve_forever()
