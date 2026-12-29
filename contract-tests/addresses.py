"""用 Django 版產生網址樣本和答案，給 src/addresses.rs 的測試比對。在 django 容器裡執行，輸出 JSON。"""
import json
import random

from linkbooks import addresses

random.seed(7391)
fixed = ["", " ", "wiki", "http://wiki", "http://wiki/", "HTTPS://A.com:443/x//", "http://a.com:80", "http://a.com:0080/", "http://a.com:/", "http://a.com:x/", "http://a.com:65536/",
         "http://[::1]/", "http://[::1]:80/", "http://[fe80::1%eth0]/", "http://[fe80::1%]/", "http://[1.2.3.4]/", "http://[v1.a]/", "http://[::1]x/", "http://x[::1]/", "http://[::1", "http://a@[::1]/",
         "http://a℀b/", "http://ａ.com/", "http://a:b@c/", "http:a.com", "http:///a", "//a.com/x", "javascript:alert(1)", "https://a.com/#!x", "https://a.com/#/x/", "https://a.com/#x", "https://a.com/?#/x",
         "https://claude.ai/artifact/JJZwu85foKMkyggSd5FtSe", "https://claude.ai/code/artifact/zzzzzzzzzzzzzzzzzzzzzz", "https://claude.ai/artifact/1111111111111112", "https://claude.ai/artifact/{00000000000000000000000000000001}",
         "https://claude.ai/artifact/00000000-0000-0000-0000-000000000001/x", "https://claude.ai:8443/artifact/00000000-0000-0000-0000-000000000001", "https://例子.台灣/路徑?查=詢", "https://İ.com/", "https://a.com/" + "x" * 1986, "https://a.com/" + "x" * 1987]
bits = ["http", "https", "HTTP", "ftp", ":", "//", "/", "a.com", "Claude.ai", "www.claude.ai", "/artifact/", "/code", "?", "#", "#/", "#!", "@", ":80", ":443", ":8080", "[", "]", "::1", "%", "1", "x=1", "é", "中", "\u2100", "\uff0f", " ", "\t", "\\", "<", "\x1c", "\xa0", "."]
for _ in range(20000):
    start = random.choice(["", "http://", "https://", "https://claude.ai/artifact/", "https://a.com"])
    fixed.append(start + "".join(random.choice(bits) for _ in range(random.randint(0, 7))))
for _ in range(3000):
    fixed.append("https://claude.ai/artifact/" + "".join(random.choice(addresses.BASE58 + "0") for _ in range(random.randint(14, 24))))
rows = []
for url in fixed:
    try:
        rows.append((url, "", addresses.key_of(addresses.checked(url))))
    except addresses.BadAddress as error:
        rows.append((url, str(error), ""))
print("JSON" + json.dumps(rows))
