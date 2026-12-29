"""共用測試的小工具：只用 Python 內建套件，只送 GET，不會改到資料。"""
import json
import os
import urllib.error
import urllib.parse
import urllib.request

BASE_URL = os.environ.get("BASE_URL", "http://127.0.0.1:18090").rstrip("/")
# 有設定時，會再拿另一個後端（通常是 Django）的回應逐項比對。兩邊要用同一份資料。
REFERENCE_URL = os.environ.get("REFERENCE_URL", "").rstrip("/")


def get(path, base=None, **params):
    """回傳 (狀態碼, 標頭, JSON 內容)；內容不是 JSON 時為 None。"""
    url = (base or BASE_URL) + path + ("?" + urllib.parse.urlencode(params) if params else "")
    try:
        response = urllib.request.urlopen(url, timeout=10)
    except urllib.error.HTTPError as error:
        response = error
    with response:
        raw = response.read()
        try:
            body = json.loads(raw)
        except ValueError:
            body = None
        return response.status, response.headers, body
