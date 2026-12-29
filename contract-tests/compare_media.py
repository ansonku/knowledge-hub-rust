"""圖片、影片和 HTML 預覽的操作。執行：contract-tests/media.sh

兩邊的編碼器不同，所以新圖片的位元組、大小和雜湊值不會相同；改成比格式、尺寸、動畫的時間，最後再比每一張的像素。"""
import io
import json
import re
import struct
import sys
import warnings

from PIL import Image, ImageChops, ImageCms, ImageDraw, ImageSequence, ImageStat, PngImagePlugin

from browser import Browser
from pair import FILES, SIDES, ZERO, Side, both, sql

warnings.simplefilter("ignore")
SEEN = ["content-type", "cache-control", "content-disposition", "content-security-policy", "x-content-type-options", "referrer-policy", "x-robots-tag",
        "permissions-policy", "cross-origin-resource-policy", "vary", "allow", "x-accel-redirect", "retry-after"]


def describe(raw):
    """格式、尺寸、每一格的時間和重複次數。"""
    with Image.open(io.BytesIO(raw)) as image:
        times = [frame.info.get("duration", 0) for frame in ImageSequence.Iterator(image)] if getattr(image, "is_animated", False) else []
        return f"{image.format} {image.size} {times} {image.info.get('loop') if times else ''} {'icc' if image.info.get('icc_profile') else ''} {sorted({'exif', 'xmp', 'comment'} & set(image.info))}"


class Media(Side):
    def __init__(self, base):
        super().__init__(base)
        self.pictures, self.made = [], []
        self.visitor = Browser(base, "192.0.2.50")

    def plain(self, text):
        # 編碼器不同，新圖片的雜湊值一定不同；影片的內容在 stored 裡比。
        return super().plain(re.sub(r'("sha256": ?")([0-9a-f]{64})(", ?"format")', lambda m: m[0] if m[2] in self.old else f"{m[1]}NEW{m[3]}", text))

    def note(self, name, answer):
        """新圖片的大小不比；image-sizes 沒有規定順序。"""
        if (answer.headers.get("Content-Type") or "").startswith("application/json"):
            text = re.sub(r'("format": ?"(?:png|jpeg|gif|webp)".*?"size": ?)\d+', r"\1 0", answer.text)
            if "image-sizes" in name and answer.status == 200:
                text = json.dumps(dict(sorted(json.loads(text).items(), key=lambda item: self.plain(item[0]))))
            answer.raw = re.sub(r"available in \d+ second", "available in N second", text).encode()
        return super().note(name, answer)

    def look(self, path, method="GET", who=None, **headers):
        """讀取，連重要的標頭一起比。"""
        who, before = who or self.who, self.who
        browser = self.people.get(who) or self.visitor
        answer = browser.ask(method, path, headers=headers)
        kind, self.who = answer.headers.get("Content-Type") or "", who
        shown = {name: answer.headers.get(name) for name in SEEN}
        shown["vary"] = "Cookie" if "Cookie" in (shown["vary"] or "") else None
        shown["retry-after"] = bool(shown["retry-after"])
        # Django 在成功的回應也附上 Allow，只有 405 時才有意義。
        shown["allow"] = ",".join(sorted({m.strip() for m in (shown["allow"] or "").split(",")} - {"", "HEAD", "OPTIONS"})) if answer.status == 405 else None
        if kind.startswith("image/"):
            text = describe(answer.raw)
            assert int(answer.headers["Content-Length"]) == len(answer.raw)
            self.pictures.append((f"{who} {path}", answer.raw))
        elif answer.status == 301:
            text, shown = answer.location, {}
        elif answer.status >= 400 and "json" not in kind:
            text, shown = "ERROR PAGE" if answer.raw else "", {"allow": shown["allow"], "cache": shown["cache-control"]}
        else:
            text = re.sub(r"available in \d+ second", "available in N second", answer.text)
        ticket = lambda text: re.sub(r"/preview/[\w-]{43}\b", "/preview/TICKET", self.plain(text))  # noqa: E731
        self.steps.append((f"{who} {method} {ticket(path)}", ticket(f"{answer.status} {shown} {text}")))
        self.who = before
        return answer

    def picture(self, document, name, raw):
        """上傳一張圖片，記下來最後比像素。"""
        body = self.send(f"/api/documents/{document}/images/", name, raw)
        if "url" in body:
            self.look(body["url"])
            self.look(body["url"] + "thumb/")
        return body

    def tables(self):
        found = super().tables()
        change = lambda row: re.sub(r'("sha256": "NEW".*?"size": )\d+', r"\1 0", row)  # noqa: E731
        found["documents_documentimage"] = sorted(map(change, found["documents_documentimage"]))
        found.pop("documents_previewticket")  # 只存雜湊值；內容由打開的結果來比
        return found

    def stored(self):
        """新的圖片和縮圖只比名稱、權限和格式。"""
        root, found = FILES / self.folder / "documents", []
        for path in (root / "images").rglob("*"):
            what = describe(path.read_bytes()) if path.is_file() else "folder"
            found.append(f"{self.plain(str(path.relative_to(root)))} {oct(path.stat().st_mode & 0o777)} {what}")
        return sorted(found + [row for row in super().stored() if not row.startswith("images")])

    def set(self, statement):
        sql(self.database, statement)


# ---- 樣本 ----------------------------------------------------------------------------------

def scene(size=(720, 500), mode="RGB"):
    image = Image.linear_gradient("L").resize(size)
    image = Image.merge("RGB", (image, image.transpose(Image.Transpose.ROTATE_180), Image.radial_gradient("L").resize(size)))
    draw = ImageDraw.Draw(image)
    draw.rectangle((40, 30, 200, 160), fill=(200, 30, 40))
    draw.ellipse((300, 200, 620, 420), fill=(20, 90, 220))
    draw.text((60, 200), "KM", fill="white", font_size=60)
    if mode in ("RGBA", "LA"):
        alpha = Image.new("L", size, 255)
        ImageDraw.Draw(alpha).ellipse((100, 100, 400, 300), fill=0)
        image.putalpha(alpha)
    return image.convert(mode)


def save(image, format, **options):
    out = io.BytesIO()
    image.save(out, format, **options)
    return out.getvalue()


def exif(turn=1, **dates):
    data = Image.Exif()
    data[0x0112] = turn
    details = data.get_ifd(0x8769)
    for tag, text in dates.items():
        details[int(tag[1:], 16)] = text
    data.get_ifd(0x8825)[2] = (25.0, 2.0, 3.0)  # GPS
    return data


def animation(format, **options):
    frames = []
    for n in range(4):
        frame = Image.new("RGBA", (300, 200), (0, 0, 0, 0))
        ImageDraw.Draw(frame).rectangle((20 + n * 50, 40, 90 + n * 50, 140), fill=(250 - n * 40, 60 * n, 90, 255))
        frames.append(frame)
    return save(frames[0], format, save_all=True, append_images=frames[1:], duration=[100, 250, 40, 900], disposal=2, **options)


def big_png(width, height):
    """只有標頭很大的圖片。"""
    import zlib
    chunk = lambda name, data: struct.pack(">I", len(data)) + name + data + struct.pack(">I", zlib.crc32(name + data))  # noqa: E731
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 1, 0, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(b"\0" * ((width // 8 + 1) * height))) + chunk(b"IEND", b"")


def samples():
    wide_color = ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB")).tobytes()
    notes = PngImagePlugin.PngInfo()
    notes.add_text("Comment", "secret")
    rgb, clear = scene(), scene(mode="RGBA")
    yield from {
        "rgb.png": save(rgb, "PNG", pnginfo=notes), "rgba.png": save(clear, "PNG"), "gray.png": save(scene(mode="L"), "PNG"), "la.png": save(scene(mode="LA"), "PNG"),
        "one.png": save(scene(mode="1"), "PNG"), "palette.png": save(rgb.quantize(64), "PNG"), "clear-palette.png": save(rgb.quantize(16), "PNG", transparency=3),
        "icc.png": save(rgb, "PNG", icc_profile=wide_color), "turned.png": save(rgb, "PNG", exif=exif(6, t9003="2023:02:03 04:05:06")), "apng.png": animation("PNG"),
        "tiny.png": save(Image.new("RGB", (1, 1), "red"), "PNG"), "tall.png": save(scene((500, 3000)), "PNG"),
        "rgb.jpg": save(rgb, "JPEG", quality=95), "gray.jpg": save(scene(mode="L"), "JPEG"), "cmyk.jpg": save(scene(mode="CMYK"), "JPEG", quality=95), "progressive.jpg": save(rgb, "JPEG", progressive=True, quality=92),
        "icc.jpg": save(rgb, "JPEG", icc_profile=wide_color), "note.jpg": save(rgb, "JPEG", comment=b"secret", quality=93), "444.jpg": save(rgb, "JPEG", subsampling=0, quality=94),
        **{f"turn{n}.jpg": save(rgb, "JPEG", exif=exif(n, t9003=f"2024:05:06 07:08:0{n}", t9011="+08:00")) for n in range(1, 9)},
        "digitized.jpg": save(scene((500, 400)), "JPEG", exif=exif(1, t9003="0000:00:00 00:00:00", t9004="2019:12:31 23:59:59", t9012="-03:30")),
        "future.jpg": save(scene((501, 400)), "JPEG", exif=exif(1, t9003="2999:01:01 00:00:00")), "badoffset.jpg": save(scene((502, 400)), "JPEG", exif=exif(1, t9003="2001:01:01 00:00:00", t9011="+15:00")),
        "still.gif": save(rgb.quantize(200), "GIF", comment=b"secret"), "moving.gif": animation("GIF", loop=0), "three.gif": animation("GIF", loop=3), "once.gif": animation("GIF"),
        "lossy.webp": save(rgb, "WEBP", quality=95), "lossless.webp": save(rgb, "WEBP", lossless=True), "alpha.webp": save(clear, "WEBP", quality=95), "icc.webp": save(clear, "WEBP", quality=95, icc_profile=wide_color),
        "exif.webp": save(rgb, "WEBP", quality=94, exif=exif(3, t9003="2022:01:02 03:04:05").tobytes()), "moving.webp": animation("WEBP", loop=2, quality=95),
    }.items()


def prepare(side):
    """清理要處理的舊資料。清理只在第一次上傳時做，所以要先準備好。"""
    side.set("""
        UPDATE mistakes_mistakeitem SET deleted_at = now() - interval '2 days' WHERE id IN (SELECT id FROM mistakes_mistakeitem ORDER BY id LIMIT 2);
        UPDATE linkbooks_linkitem SET deleted_at = now() - interval '2 days' WHERE id IN (SELECT id FROM linkbooks_linkitem ORDER BY id LIMIT 5) OR group_id = (SELECT id FROM linkbooks_linkgroup ORDER BY id LIMIT 1);
        UPDATE documents_documentimage SET uploaded_at = now() - interval '2 days';
        UPDATE documents_sitesettings SET storage_limit = NULL, require_admin_mfa = false, image_max_mb = 1, video_max_mb = 10;
    """)
    # 有人臉的圖片裡，留一半沒有版本使用。
    side.set("DELETE FROM documents_versionimage WHERE image_id IN (SELECT DISTINCT image_id FROM faces_face ORDER BY image_id LIMIT 5)")
    side.set("UPDATE documents_documentimage SET uploaded_at = now() - interval '23 hours' WHERE id = (SELECT min(id::text)::uuid FROM documents_documentimage WHERE id IN (SELECT image_id FROM faces_face))")
    root = FILES / side.folder / "documents"
    (root / "videos").mkdir(exist_ok=True)


def reading(side):
    """每一張原有的圖片和影片，四種身分；還有封面的範圍。"""
    rows = [row.split("|") for row in sql(side.database, "SELECT id, document_id, width, height FROM documents_documentimage ORDER BY id").splitlines()]
    for at, (image, *_) in enumerate(rows):
        for who in ("rt-admin", "訪客") if at % 8 else ("rt-admin", "rt-editor", "rt-viewer", "訪客"):
            for end in ("", "thumb/", "cover/"):
                side.look(f"/api/images/{image}/{end}", who=who)
    side.who = "rt-admin"
    seen = {}
    for image, document, width, height in rows:
        seen.setdefault(document, (image, int(width), int(height)))
    public = sql(side.database, "SELECT document_id FROM documents_articlepublication").split()
    chosen = [pk for pk in seen if pk in public][:3] + [pk for pk in seen if pk not in public][:3]
    for ratio in ("4:3", "16:10"):
        side.set(f"UPDATE documents_sitesettings SET cover_ratio = '{ratio}'")
        for document in chosen:
            image, width, height = seen[document]
            part = min(width, height)
            for crop in ({"x": 0, "y": 0, "width": part}, {"x": width - part, "y": 5, "width": part - 9}):
                side.do("PATCH", f"/api/documents/{document}/", {"cover_image": image, "cover_crop": crop})
                for who in ("rt-admin", "訪客"):
                    side.look(f"/api/images/{image}/cover/", who=who)
    side.do("PATCH", f"/api/documents/{chosen[0]}/", {"cover_crop": None})
    side.look(f"/api/images/{seen[chosen[0]][0]}/cover/")
    for document in list(seen)[:12]:
        for path in ("image-sizes/", "album-cover/"):
            answer = side.people["rt-viewer"].ask("GET", f"/api/documents/{document}/{path}")
            body = json.loads(answer.raw)
            side.steps.append((f"{path} {document}", f"{answer.status} {answer.headers.get('Cache-Control')} {json.dumps(body, sort_keys=True)}"))
    videos = sql(side.database, "SELECT id FROM documents_documentvideo ORDER BY id").split()
    for path in [f"/api/videos/{pk}/" for pk in (*videos, ZERO, "x")] + [f"/api/images/{ZERO}/{end}" for end in ("", "thumb/", "cover/")] + ["/api/images/x/", f"/api/documents/{ZERO}/image-sizes/", f"/api/documents/{ZERO}/album-cover/"]:
        for who in ("rt-viewer", "訪客"):
            side.look(path, who=who)
    for method, path in (("POST", f"/api/images/{ZERO}/"), ("HEAD", f"/api/images/{rows[0][0]}/"), ("DELETE", f"/api/videos/{ZERO}/"), ("GET", f"/api/documents/{ZERO}/images/"), ("GET", f"/api/documents/{ZERO}/videos/"), ("GET", f"/api/images/{rows[0][0]}")):
        side.look(path, method, who="訪客")
    # 錯題本和連結本關掉之後，它們的圖片也看不到。
    note = sql(side.database, "SELECT i.id FROM documents_documentimage i JOIN documents_document d ON d.id = i.document_id WHERE d.presentation = 'mistakes' ORDER BY 1 LIMIT 1").strip()
    book = sql(side.database, "SELECT id FROM documents_document WHERE presentation = 'links' LIMIT 1").strip()
    borrowed = rows[-1][0]
    side.set(f"UPDATE documents_documentimage SET document_id = '{book}' WHERE id = '{borrowed}'")
    for on in ("true", "false"):
        side.set(f"UPDATE mistakes_mistakesettings SET enabled = {on}; UPDATE linkbooks_linksettings SET enabled = {on}")
        for who in ("rt-admin", "rt-editor", "訪客"):
            side.look(f"/api/images/{note}/", who=who)
            side.look(f"/api/images/{borrowed}/", who=who) if on == "false" or who != "rt-admin" else None
    side.set(f"UPDATE documents_documentimage SET document_id = '{rows[-1][1]}' WHERE id = '{borrowed}'; UPDATE mistakes_mistakesettings SET enabled = true; UPDATE linkbooks_linksettings SET enabled = true")


def uploading(side):
    side.who = "rt-editor"
    # 第一次上傳會清理，再來才開始放新的圖片。
    home = side.do("POST", "/api/documents/new/", {"title": "媒體 測試"})["id"]
    at = f"/api/documents/{home}/"
    for name, raw in samples():
        body = side.picture(home, name, raw)
        side.made.append((name, body.get("id"), body.get("format")))
    first = dict((name, pk) for name, pk, _ in side.made)["rgb.png"]
    side.picture(home, "again.png", save(scene(), "PNG"))
    # 先沒有拍攝時間，再傳一次有時間的。
    side.picture(home, "later.jpg", save(scene((400, 300)), "JPEG"))
    side.picture(home, "later.jpg", save(scene((400, 300)), "JPEG", exif=exif(1, t9003="2021:01:01 01:01:01", t9011="+09:00")))
    whole, png, gif = save(scene(), "JPEG", quality=91), save(scene(), "PNG"), animation("GIF")
    bad = {"half.jpg": whole[: len(whole) // 2], "end.jpg": whole[:-2], "more.jpg": whole + b"more", "half.png": png[: len(png) // 2], "half.gif": gif[: len(gif) // 2], "half.webp": save(scene(), "WEBP")[:5000],
           "a.svg": b"<svg xmlns='http://www.w3.org/2000/svg'/>", "a.png": b"hello", "head.png": png[:8], "empty.png": b"", "a.bmp": save(scene(), "BMP")[:9000], "wide.png": big_png(8000, 5001), "edge.png": big_png(8000, 5000),
           "big.png": png + b"\0" * 1024 * 1024, "photo.jpg": b"\xff\xd8\xff\xe0", "riff.webp": b"RIFF\0\0\0\0WEBPVP8 "}
    for name, raw in bad.items():
        side.send(at + "images/", name, raw)
    side.send(at + "images/")
    side.send(at + "images/", file="x")
    side.do("POST", at + "images/", {"file": "x"})
    side.do("POST", at + "images/", "{")

    mp4, webm = b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2avc1mp41" + bytes(range(256)) * 900, b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\x82\x84webm" + b"v" * 5000
    film = side.send(at + "videos/", "a.mov", mp4)
    side.send(at + "videos/", "b.mp4", mp4)
    other = side.send(at + "videos/", "b.txt", webm)
    for name, raw in {"a.mov": b"\0\0\0\x14ftypqt  \0\0\0\0", "a.mkv": webm.replace(b"webm", b"matroska"), "a.mp4": b"", "b.mp4": b"hello", "big.mp4": mp4 + b"\0" * 10 * 1024 * 1024}.items():
        side.send(at + "videos/", name, raw)
    side.send(at + "videos/")
    # 用到的圖片和影片，公開之後訪客才看得到。
    text = f"![a](/api/images/{first}/)\n<video src=\"{film['url']}\"></video>\n".encode()
    version = side.send(at + "versions/", "a.md", text)["current_version"]["id"]
    side.do("GET", at + "image-sizes/")
    side.do("GET", at + "album-cover/")
    paths = (f"/api/images/{first}/", f"/api/images/{first}/thumb/", f"/api/images/{side.made[1][1]}/", film["url"], other["url"])
    for step in range(3):
        side.who = "rt-admin"
        if step == 1:
            side.do("POST", at + "publication/", {"version": version, "title": "媒體 測試"})
        if step == 2:
            side.do("PATCH", at, {"cover_image": side.made[1][1]})
        for path in paths:
            for who in ("rt-viewer", "訪客"):
                side.look(path, who=who)

    # 不能上傳的文件和人。
    page = side.send("/api/documents/", "page.html", b"<h1>x</h1><script>1</script>")["id"]
    note, book = (sql(side.database, f"SELECT id FROM documents_document WHERE presentation = '{kind}' ORDER BY id LIMIT 1").strip() for kind in ("mistakes", "links"))
    small = save(scene((300, 200)), "PNG")
    for document in (page, note, book, ZERO, "x"):
        side.send(f"/api/documents/{document}/images/", "a.png", small)
        side.send(f"/api/documents/{document}/videos/", "a.mp4", mp4)
    side.set("UPDATE documents_sitesettings SET storage_limit = 1073741824; UPDATE documents_documentvideo SET size = 1073741824")
    side.send(at + "images/", "a.png", small)
    side.send(at + "videos/", "a.mp4", mp4)
    side.set(f"UPDATE documents_sitesettings SET storage_limit = NULL; UPDATE documents_documentvideo SET size = {len(mp4)} WHERE document_id = '{home}' AND format = 'mp4'")
    side.do("DELETE", at)
    side.send(at + "images/", "a.png", small)
    for path in paths:
        side.look(path)
    side.who = "rt-viewer"
    side.send(at + "images/", "a.png", small)
    for _ in range(32):
        side.send(at + "videos/", "a.mp4", webm)
    side.look(at + "images/", "POST", who="訪客")


def previews(side):
    side.who = "rt-admin"
    d = "/api/documents/"
    page = "<!doctype html><h1>第一版</h1><script>document.title = 1</script>".encode()
    one = side.send(d, "run.html", page)
    at, v1 = f"{d}{one['id']}/", one["current_version"]["id"]
    v2 = side.send(at + "versions/", "run.html", page + b"<p>2")["current_version"]["id"]
    text = side.do("POST", d + "new/", {"title": "不是 HTML"})
    side.do("POST", at + "publication/", {"version": v1, "title": "run"})
    away = {"CF-Connecting-IP": "192.0.2.1"}  # 不是在自己的電腦上開發

    def ask(path, body=None, who="rt-viewer", **headers):
        """取得票券，回傳網址。"""
        browser = side.people.get(who) or side.visitor
        kind = {"Content-Type": "application/json", "X-CSRFToken": browser.cookies.get("csrftoken", "")}
        answer = browser.ask("POST", path, json.dumps(body or {}), {**kind, **headers})
        ticket = answer.text if answer.status != 201 else re.sub(r"/preview/[\w-]{43}/", "/preview/TICKET/", answer.text)
        ticket = re.sub(r"available in \d+ second", "available in N second", ticket)
        side.steps.append((f"{who} 執行 {side.plain(path)} {side.plain(str(body))}", side.plain(f"{answer.status} {answer.headers.get('Cache-Control')} {ticket}")))
        return json.loads(answer.raw).get("url", "/preview/none/") if answer.raw else "/preview/none/"

    run, read, public = at + "preview/", f"/api/read/articles/{one['id']}/run/", f"/api/public/articles/{one['id']}/run/"
    for site, mode in ((False, "static"), (True, "static"), (False, "interactive"), (True, "interactive")):
        side.set(f"UPDATE documents_sitesettings SET html_run_enabled = {site}")
        side.do("PUT", at + "html-mode/", {"html_mode": mode})
        for headers in ({}, away, {"X-Forwarded-Proto": "https"}, {"Host": "127.0.0.1:5"}):
            for path, body in ((run, {"version": v2}), (f"{at}versions/{v1}/preview/", None), (read, None), (public, None)):
                url = ask(path, body, "訪客" if path == public else "rt-viewer", **headers)
                side.look(url, who="訪客", **headers)
                side.look(url, who="訪客", **headers)
        # 換一種方式打開。
        side.look(ask(run, {"version": v2}), who="訪客", **away)
    for body in ({}, {"version": v1}, {"version": v2.upper()}, {"version": None}, {"version": 5}):
        ask(run, body)
    side.do("POST", run, "{")
    for path in (f"{d}{text['id']}/preview/", f"{d}{ZERO}/preview/", f"{at}versions/{ZERO}/preview/", f"{at}versions/{text['current_version']['id']}/preview/", f"/api/read/articles/{text['id']}/run/", f"/api/public/articles/{ZERO}/run/",
                 f"/api/public/articles/{text['id']}/run/"):
        ask(path)
    for path in (run, read):
        ask(path, who="訪客")
        side.look(path)
    side.look(public, who="訪客")

    # 拿到票券之後情況改變。
    for before, after in (("UPDATE documents_sitesettings SET html_run_enabled = false", "UPDATE documents_sitesettings SET html_run_enabled = true"),
                          (f"UPDATE documents_document SET html_mode = 'static' WHERE id = '{one['id']}'", f"UPDATE documents_document SET html_mode = 'interactive' WHERE id = '{one['id']}'"),
                          (f"UPDATE documents_document SET is_trashed = true WHERE id = '{one['id']}'", f"UPDATE documents_document SET is_trashed = false WHERE id = '{one['id']}'"),
                          (f"UPDATE documents_document SET current_version_id = '{v1}' WHERE id = '{one['id']}'", f"UPDATE documents_document SET current_version_id = '{v2}' WHERE id = '{one['id']}'"),
                          (f"UPDATE documents_articlepublication SET version_id = '{v2}' WHERE document_id = '{one['id']}'", f"UPDATE documents_articlepublication SET version_id = '{v1}' WHERE document_id = '{one['id']}'"),
                          ("UPDATE users_user SET is_active = false WHERE username = 'rt-viewer'", "UPDATE users_user SET is_active = true WHERE username = 'rt-viewer'"),
                          ("UPDATE users_user SET session_version = session_version + 1 WHERE username = 'rt-editor'", "UPDATE users_user SET session_version = session_version - 1 WHERE username = 'rt-editor'"),
                          ("UPDATE documents_previewticket SET expires_at = now()", "SELECT 1"), ("DELETE FROM documents_previewticket", "SELECT 1")):
        urls = [ask(run, {"version": v2}, **away), ask(f"{at}versions/{v1}/preview/", who="rt-editor", **away)]
        # 公開站每分鐘最多 20 次，所以每次換一個位址。
        side.visitor.address = f"192.0.2.{60 + len(side.steps) % 150}"
        urls.append(ask(public, who="訪客", **away))
        side.set(before)
        for url in urls:
            side.look(url, who="訪客", **away)
        side.set(after)
    url = ask(run, {"version": v2})
    for method, path in (("HEAD", url), ("OPTIONS", url), ("GET", url.rstrip("/")), ("GET", "/preview/a.b/"), ("GET", "/preview/a%20b/"), ("GET", "/preview/"), ("GET", "/preview/" + "x" * 43 + "/"), ("GET", url), ("GET", url)):
        side.look(path, method, who="訪客")
    side.visitor.address = "192.0.2.250"
    for _ in range(22):
        ask(public, who="訪客")


def pixels(theirs, mine, most_shift=1):
    """兩邊的同一張圖片看起來要一樣：平均每個顏色差多少（0 到 255）。

    WebP 和 JPEG 的壓縮雜訊本來就不同，所以先縮成四分之一再比；方向、位置或顏色錯了仍然看得出來。
    同一張縮圖用 Pillow 的品質 80 和 81 各壓一次就會差到 2.0，所以超過 2.5 才算不同；整張的平均顏色則不能差到 1。"""
    wrong, worst, most, seen = 0, 0, {}, set()
    for (name, a), (_, b) in zip(theirs.pictures, mine.pictures):
        if a == b or (a, b) in seen:
            continue
        seen.add((a, b))
        with Image.open(io.BytesIO(a)) as one, Image.open(io.BytesIO(b)) as two:
            for at in range(getattr(one, "n_frames", 1)):
                one.seek(at), two.seek(at)
                # 透明的地方是什麼顏色沒有關係。
                flat = [Image.alpha_composite(Image.new("RGBA", side.size, "white"), side.convert("RGBA")).convert("RGB").reduce(4 if min(side.size) >= 4 else 1) for side in (one, two)]
                difference = max(ImageStat.Stat(ImageChops.difference(*flat)).mean)
                shift = max(abs(x - y) for x, y in zip(*(ImageStat.Stat(side).mean for side in flat)))
                worst = max(worst, difference)
                if difference > 2.5 or shift > most_shift:
                    wrong += 1
                    most[name] = round(difference, 1)
    names = {pk: name for name, pk, _ in theirs.made if pk}
    for name, difference in list(most.items())[:15]:
        print(f"✗ 像素不同 {next((label for pk, label in names.items() if pk in name), name)}（{name[-7:]}）：平均 {difference}")
    print(f"像素：比對 {len(theirs.pictures)} 張，平均差異最多 {worst:.2f}，{wrong} 張太大")
    return wrong


if __name__ == "__main__":
    PARTS = {"reading": (reading, previews), "writing": (prepare, uploading)}
    theirs, mine, wrong = both(Media, *PARTS[sys.argv[1]])
    sizes = [sum(int(row) for row in sql(SIDES[side.base][1], f"SELECT size FROM documents_documentimage WHERE id::text = ANY('{{{','.join(pk for _, pk, _ in side.made if pk)}}}')").split()) for side in (theirs, mine)]
    mine.made and print(f"樣本圖片的總大小：Django {sizes[0]:,}、Rust {sizes[1]:,} 位元組")
    sys.exit(bool(wrong + pixels(theirs, mine)))
