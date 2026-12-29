"""人物頁和管理中心的 AI 頁：開啟辨識、上傳、命名、確認建議、找出更多、改名、合併、刪除。
km 的 tests/ui 沒有這一套，所以放在這裡；由 contract-tests/ui.sh 執行，連到假的 ai 服務。"""
import struct
import zlib

from playwright.sync_api import sync_playwright

from harness import BASE, check, finish, login, out, stamp


def png(width, height):
    """上下兩色的圖片；假的 ai 服務用大小決定有哪些臉。"""
    rows = b"".join(b"\0" + (bytes((40, 120, 200)) if y < height / 2 else bytes((230, 180, 90))) * width for y in range(height))
    chunk = lambda name, data: struct.pack(">I", len(data)) + name + data + struct.pack(">I", zlib.crc32(name + data))  # noqa: E731
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")


def run(b):
    c, pg, h = login(b, "admin")
    get = lambda path: c.request.get(f"{BASE}{path}").json()  # noqa: E731
    shot = lambda name: pg.screenshot(path=str(out / f"people-{name}.png"), full_page=True)  # noqa: E731

    def until(question, seconds=75):
        """faces 服務閒置時最多 30 秒才看一次。"""
        for _ in range(seconds * 2):
            if question():
                return True
            pg.wait_for_timeout(500)
        return False

    def upload(width):
        answer = c.request.post(f"{BASE}/api/documents/{album}/images/", headers=h, multipart={"file": {"name": "a.png", "mimeType": "image/png", "buffer": png(width, 240)}})
        assert answer.status == 201, answer.text()

    album = c.request.post(f"{BASE}/api/documents/new/", headers=h, data={"title": f"家庭相簿 {stamp}"}).json()["id"]
    pg.goto(f"{BASE}/app/admin/ai/")
    pg.locator("#faces-h").wait_for()
    check("AI page: the model answers through the ai service", lambda: "測試模型" in pg.locator("main").inner_text())
    pg.locator("#faces-enabled").click()
    pg.get_by_role("alertdialog").get_by_role("button", name="開啟").click()
    check("turned on", lambda: get("/api/admin/faces/")["settings"]["enabled"])
    upload(320)
    check("the faces service looked at the picture", until(lambda: get("/api/faces/status/")["unnamed"] == 2))
    pg.reload()
    check("AI page: service running, two faces", lambda: "執行中" in pg.locator("main").inner_text() and "2\n張臉" in pg.locator("main").inner_text(), lambda: pg.locator("main").inner_text()[:500])
    shot("ai")

    pg.goto(f"{BASE}/app/people/")
    faces = pg.locator(".unnamed .face")
    check("two unnamed faces", lambda: faces.count() == 2)
    check("their pictures load", lambda: pg.evaluate("[...document.querySelectorAll('.unnamed .face img')].every(i => i.complete && i.naturalWidth === i.naturalHeight && i.naturalWidth > 20)"))
    shot("unnamed")
    for name in ("媽媽", "爸爸"):
        left = faces.count()
        faces.first.click()
        pg.locator("#face-name").fill(name)
        pg.locator(".p-dialog").get_by_role("button", name="命名").click()
        pg.locator(".p-dialog").wait_for(state="detached")
        check(f"named {name}", lambda: pg.locator(".person", has_text=name).count() == 1 and faces.count() == left - 1)
    mom = next(one["id"] for one in get("/api/faces/people/")["people"] if get(f"/api/faces/people/{one['id']}/faces/?state=confirmed")["faces"][0]["id"] == min(
        get(f"/api/faces/people/{two['id']}/faces/?state=confirmed")["faces"][0]["id"] for two in get("/api/faces/people/")["people"]))
    name = get(f"/api/faces/people/{mom}/")["name"]

    # 同一個人的另一張照片：服務建議是誰。
    upload(321)
    check("the new face is suggested", until(lambda: get("/api/faces/status/")["pending"] == 1))
    pg.goto(f"{BASE}/app/people/")
    check("the person has one to confirm", lambda: "1 待確認" in pg.locator(".person", has_text=name).inner_text())
    shot("people")
    pg.locator(".person", has_text=name).click()
    pg.locator(".tab", has_text="待確認").click()
    pg.locator(".face").first.wait_for()
    shot("pending")
    pg.get_by_role("button", name=f"確認是{name}").click()
    check("confirmed", lambda: get(f"/api/faces/people/{mom}/")["confirmed"] == 2)
    pg.locator(".tab", has_text="照片").click()
    check("both photos are listed", lambda: pg.locator(".photo img").count() == 2)
    shot("person")
    pg.locator(".tab", has_text="待確認").click()
    pg.get_by_role("button", name="找出更多").click()
    check("the service answers 找出更多", until(lambda: pg.locator(".found").count() == 1, 40))

    pg.get_by_role("button", name="改名").click()
    pg.locator("#rename").fill("外婆")
    pg.locator(".p-dialog").get_by_role("button", name="儲存").click()
    check("renamed", lambda: pg.locator("h1").inner_text() == "外婆")
    pg.get_by_role("button", name="合併到").click()
    pg.locator(".p-dialog .p-select").click()
    pg.locator(".p-select-option").first.click()
    pg.locator(".p-dialog").get_by_role("button", name="合併到").click()
    check("merged into the other", lambda: [one["photos"] for one in get("/api/faces/people/")["people"]] == [2])

    ce, editor, _ = login(b, "editor")
    check("an editor may not ask", ce.request.get(f"{BASE}/api/faces/people/").status == 403)
    editor.wait_for_timeout(500)
    check("editor: no 人物 in the menu", lambda: editor.locator("nav a", has_text="人物").count() == 0)
    ce.close()


with sync_playwright() as p:
    browser = p.chromium.launch()
    try:
        run(browser)
    finally:
        browser.close()
finish()
