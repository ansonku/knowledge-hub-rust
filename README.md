# km-rust

Knowledge Hub 後端的 Rust 版（Axum、SQLx），目的是和 Django 版比較效能。前端沿用 km 的 Vue。

- **API** 以 `km/docs/docs/api/openapi.yaml` 為準，回應要和 Django 版逐字相同。
- **資料庫結構** 和 Django 版完全相同（`schema.sql`），兩邊可以用同一份資料。
- 不包括人臉辨識。

## 啟動

需要 km 的開發站正在執行。

```bash
scripts/copy-dev-data.sh    # 建立自己的資料庫，並複製開發站的資料（只讀取開發站）
scripts/run.sh              # http://127.0.0.1:18090，用 LISTEN 可以換位址
```

## 檢查

```bash
cargo test                                  # 單元測試
scripts/check-schema.sh                     # 資料庫結構和 Django 相同
python3 contract-tests/compare.py           # 同一個請求的回應和 Django 相同
python3 contract-tests/coverage.py          # 完成了多少端點，加 --missing 列出還缺的
contract-tests/run.sh                       # 公開文章的共用測試
contract-tests/accounts.sh                  # 登入、權限、雙因素驗證、成員管理：同一套操作的結果和 Django 相同
contract-tests/documents.sh                 # 文件、版本、集合、標籤、回收桶、發布：讀取每一份文件，並在兩份複製的資料上做同一套操作
contract-tests/media.sh                     # 圖片、影片、HTML 預覽：各種格式、壞掉的檔案、權限、清理，並比對每一張圖片的像素（需要 Python 的 Pillow）
contract-tests/html.sh                      # HTML 閱讀版：隨機樣本的過濾結果和 Django 相同
contract-tests/setup.sh                     # 首次設定：在兩個暫時的空資料庫比對
contract-tests/comments.sh                  # 留言、審核、通知
contract-tests/mistakes.sh                  # 錯題本
contract-tests/linkbooks.sh                 # 連結本
contract-tests/connect.sh                   # AI 工具連線：同意頁、權杖、MCP 工具、管理連線（兩部分同時跑）
contract-tests/addresses.sh                 # 連結本的網址規則：兩萬多個樣本的結果和 Django 相同
```

`accounts.sh` 會在 Rust 版自己的資料庫重建 `rt-` 開頭的測試帳號，並清掉那裡的次數限制；不會動到開發站。重跑以前要重新啟動 Rust 版，否則上一次猜錯密碼的次數還算著。

`documents.sh`、`media.sh`、`comments.sh`、`mistakes.sh`、`linkbooks.sh` 和 `connect.sh` 各自用複製出來的資料，可以同時執行；要先建立一次測試帳號，再設定 `KEEP_ACCOUNTS=1`，否則後開始的會讓先開始的登出。

`BASE_URL` 指定 Rust 版的位址，`REFERENCE_URL` 指定 Django 的位址。`compare.py` 會大量讀取，但不會寫入資料。

## 維護

`km-rust clear-comments` 立刻清理留言的暫存資料；伺服器執行時每小時會自動做一次。

## 進度

- [x] 1. 公開站：文章、搜尋、集合、精選、熱門、瀏覽計數、`/articles/` 入口頁
- [x] 2. 登入、session、CSRF、權限、雙因素驗證、成員管理、首次設定
- [x] 3. 文件、版本、集合與標籤、回收桶、會員閱讀、發布管理
- [x] 4. 圖片、影片、HTML 預覽
- [x] 5. 留言、錯題本、連結本、AI 工具連線（OAuth、MCP）
- [ ] 6. 網站設定、管理中心、Telegram、備份與還原

## 已知的差異

- 次數限制放在記憶體，重新啟動後歸零（Django 版放在資料庫）。
- `/api/` 底下找不到網址時，HTML 外觀比較簡單；`OPTIONS` 回 405，不提供 Django REST framework 的說明。
- 還沒有 Google 登入：行為和 Django 版沒有設定 `GOOGLE_CLIENT_ID` 時相同，已綁定的帳號也還不能在這裡解除綁定。
- 首次設定時「從備份還原」和「接手」的部分屬於第 6 階段。
- 雙因素驗證頁會顯示啟用日期和上次使用的時間；Django 版的範本取錯欄位，這兩項一直是空的。
- 所有帳號頁面都不讓瀏覽器快取；Django 版只有一部分頁面這樣做。
- 每日瀏覽數以 America/Chicago 換日，和 Django 版目前的行為相同（它沒有設定 `TIME_ZONE`）。
- 先檢查權限才接收內容：沒有權限的人送出格式錯誤的內容時得到 403，Django 版會先解析，得到 400。
- 改文件、發布和留言時還不會送出 Telegram 通知，屬於第 6 階段。
- 圖片用不同的編碼器重新編碼，所以同一張圖片在兩邊存下來的位元組、`size` 和 `sha256` 不同，格式、尺寸、拍攝時間和動畫的時間相同。同一張圖片先後從兩邊上傳到同一份文件時，會被當成兩張。
- 內容損壞的 PNG（檢查碼不對）會被拒絕；Django 版只要讀得到像素就會接受。
- 影片和 Django 版一樣只回 `X-Accel-Redirect`，要經過 Nginx 才會真的送出內容；Nginx 要能讀 `videos/`。
- 只收到一半的影片放在 `staging/`，不在 `videos/`；當機留下的檔案同樣在 24 小時後清掉。
- 公開留言取得代號的網址，id 格式錯誤而且方法不對時回 405，Django 版回 404。
- 換權杖時網址帶了查詢參數的錯誤回應多了 `Cache-Control: no-store`；拒絕的網頁一律不讓瀏覽器快取。
- 一個連線勾選的書依加入的順序列出；Django 版沒有規定順序。
