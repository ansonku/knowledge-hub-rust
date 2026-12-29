"""對照 km 的 API 文件（openapi.yaml），列出 Rust 版還缺哪些端點。不包括人臉辨識。

只送 OPTIONS：Rust 版會用 405 和 Allow 標頭回報有哪些方法，所以不會動到資料。
用法：python3 contract-tests/coverage.py [--missing]
"""
import collections
import json
import pathlib
import re
import sys
import urllib.error
import urllib.request

from client import BASE_URL

SPEC = pathlib.Path(__file__).resolve().parents[2] / "km/docs/docs/api/spec.js"
METHODS = {"get", "post", "put", "patch", "delete"}


def allowed(path):
    path = re.sub(r"\{[^}]*\}", "00000000-0000-0000-0000-000000000000", path)
    try:
        response = urllib.request.urlopen(urllib.request.Request(BASE_URL + path, method="OPTIONS"), timeout=10)
    except urllib.error.HTTPError as error:
        response = error
    with response:
        return {m.strip().lower() for m in response.headers.get("Allow", "").split(",") if m.strip()}


paths = json.loads(SPEC.read_text(encoding="utf-8").split("window.SPEC.paths = ")[1].rstrip().rstrip(";"))
done, missing = collections.Counter(), collections.defaultdict(list)
for path, item in paths.items():
    if "/faces/" in path:
        continue
    found = allowed(path)
    for method in METHODS & set(item):
        group = (item[method].get("tags") or ["其他"])[0]
        if method in found:
            done[group] += 1
        else:
            missing[group].append(f"{method.upper():6} {path}")
total = sum(done.values()) + sum(map(len, missing.values()))
print(f"已完成 {sum(done.values())} / {total} 個端點（不含人臉辨識）")
for group in sorted(set(done) | set(missing)):
    print(f"  {group}：{done[group]} / {done[group] + len(missing[group])}")
    if "--missing" in sys.argv:
        for line in sorted(missing[group]):
            print("     ", line)
