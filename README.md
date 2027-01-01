# km-rust

Knowledge Hub 後端的 Rust 版（Axum、SQLx），目的是和 Django 版比較效能。前端沿用 km 的 Vue。

- **API** 以 `km/docs/docs/api/openapi.yaml` 為準，回應要和 Django 版逐字相同。
- **資料庫結構** 和 Django 版完全相同（`schema.sql`），兩邊可以用同一份資料。
- **人臉辨識** 的計算由 km 的 `ai` 服務（Python 映像檔，不修改）做，其他都在 Rust 版。

## 啟動

需要 km 的開發站正在執行，主機要有 `pdftotext`（Debian、Ubuntu 的套件是 `poppler-utils` 和 `poppler-data`），上傳 PDF 時用來抽出文字。

```bash
scripts/copy-dev-data.sh    # 建立自己的資料庫，並複製開發站的資料（只讀取開發站）
scripts/run.sh              # http://127.0.0.1:18090，用 LISTEN 可以換位址
```

網站以外還有三個服務，和 Django 版一樣各自執行，需要時再開：

```bash
scripts/run.sh messenger       # Telegram：送出通知、接收照片和按鈕、清理留言的暫存資料
scripts/run.sh faces           # 人臉辨識：把新圖片送給 ai 服務（用 AI_URL 指定位址，預設 http://ai:8000）
scripts/run.sh backup-worker   # 執行管理中心排入的備份、刪除、還原和重設，以及自動備份
```

- 同一個 Bot 只能有一個 messenger 在接收，不要用正式站或開發站正在使用的 Bot token。
- `backup-worker` 需要 `pg_dump` 和 `psql`（版本要和資料庫相同或更新），資料庫帳號要能建立和刪除資料庫。`BACKUP_ROOT` 和 `DOCUMENT_STORAGE` 要在同一個磁碟，備份才能用連結而不必複製檔案。
- 還原和重設會換掉整個資料庫和所有文件；開始之前會先自動備份目前的狀態，失敗時自動換回來。

## 用 Docker 執行

```bash
docker build -t km-rust .
docker compose -f deploy/compose.yaml up -d --build    # 整個網站（後端、備份、Telegram、人臉辨識、km 的前端），http://localhost:18090
```

設定放在 `deploy/.env`，名稱和 km 的 `.env` 相同，至少要有 `POSTGRES_PASSWORD` 和 `DJANGO_SECRET_KEY`。

映像檔只有編譯好的執行檔（網頁範本和資料庫結構也包在裡面），沒有原始碼。

映像檔也能直接換掉 km 的 `knowledge-hub-backend`：`deploy/nas/compose.yaml` 和 `start.sh` 裡的 `python manage.py …` 會轉給 km-rust 執行，不用修改。

啟動時會先建立或更新資料庫結構，再補上搜尋文字、完成中斷的刪除、清掉沒有使用的檔案。資料庫的更新和 Django 版共用同一份紀錄，兩個版本可以輪流使用同一個資料庫。

## 部署到 NAS 或 VPS

主機只需要 Docker 和 `deploy/nas/` 裡的兩個檔案，不需要原始碼。用法和 km 的 `start.sh` 相同：

```bash
sudo ./start.sh          # 第一次：問公開網址、產生 .env 和密鑰、下載並啟動；之後：匯出資料庫、更新、重新啟動
sudo ./start.sh status   # 版本、服務、最近的部署
sudo ./start.sh stop
sudo ./start.sh backup | backup-list | backup-restore 名稱 | backup-export 名稱 資料夾 | backup-import 檔案 | reset
```

- 後端用 `ghcr.io/ansonku/knowledge-hub-rust`，版本由 `.env` 的 `HUB_VERSION` 決定（`main` 或 `sha-<commit>`）；前端和 `ai` 用 km 發布的映像檔，版本由 `HUB_WEB_VERSION` 決定。
- 預設的名稱（`knowledge-hub-rust`）、埠（18090）和網段都和 km 不同，兩個版本可以在同一台主機執行，資料各自獨立。開發時 `scripts/run.sh` 和比對測試也預設用 18090，在同一台電腦要用 `LISTEN`、`BASE_URL` 或 `HUB_PORT` 錯開。
- 要把 km 的資料搬過來：在 km 執行 `backup-export`，在這裡執行 `backup-import` 和 `backup-restore`。`.env` 的 `MFA_ENCRYPTION_KEY` 和 `DJANGO_SECRET_KEY` 要和 km 相同，否則雙因素驗證和 Telegram bot 的設定會無法解密。
- 映像檔如果是私人的，主機要先登入：`sudo docker login ghcr.io`，密碼用有 `read:packages` 權限的 token。

CI（`.github/workflows/checks.yml`）在開 PR 時檢查格式、clippy、單元測試，並建立映像檔、用 `start.sh` 實際安裝一次。合併到 `main` 後，同樣的檢查在 Intel／AMD 和 ARM 主機都通過才發布映像檔。兩種情況都會再執行瀏覽器測試（`ui.sh`），目前沒過也不擋發布。

## 檢查

```bash
cargo test                                  # 單元測試
scripts/check-schema.sh                     # 資料庫結構和 Django 相同
scripts/save-upgrades.sh                    # Django 新增資料庫遷移時，重新產生 upgrades.sql（更新舊的資料庫時使用）
scripts/save-initial-data.sh                # Django 的資料庫結構有變動時，重新產生 initial-data.sql（重設網站時使用）
python3 contract-tests/compare.py           # 同一個請求的回應和 Django 相同
python3 contract-tests/coverage.py          # 完成了多少端點，加 --missing 列出還缺的
contract-tests/run.sh                       # 公開文章的共用測試
contract-tests/accounts.sh                  # 登入、權限、雙因素驗證、成員管理：同一套操作的結果和 Django 相同
contract-tests/documents.sh                 # 文件（包括 PDF）、版本、集合、標籤、回收桶、發布：讀取每一份文件，並在兩份複製的資料上做同一套操作
contract-tests/media.sh                     # 圖片、影片、HTML 預覽：各種格式、壞掉的檔案、權限、清理，並比對每一張圖片的像素（需要 Python 的 Pillow）
contract-tests/html.sh                      # HTML 閱讀版：隨機樣本的過濾結果和 Django 相同
contract-tests/setup.sh                     # 首次設定：在兩個暫時的空資料庫比對
contract-tests/comments.sh                  # 留言、審核、通知
contract-tests/mistakes.sh                  # 錯題本
contract-tests/linkbooks.sh                 # 連結本
contract-tests/connect.sh                   # AI 工具連線：同意頁、權杖、MCP 工具、管理連線（兩部分同時跑）
contract-tests/clipper.sh                   # 網頁剪藏：擴充功能登入、收藏文章和圖片、管理連線（需要 Python 的 Pillow）
contract-tests/admin.sh                     # 網站設定和管理中心
contract-tests/messaging.sh [photos|service]    # Telegram 設定頁和通知、傳照片、messenger 服務；連到假的 Telegram
contract-tests/backups.sh                   # 備份頁、維護頁、首次設定時還原
contract-tests/backup-service.sh [service|restore|older|reset]   # backup 指令、自動備份、還原、重設，以及兩個版本互相使用對方的備份
contract-tests/google.sh                    # Google 登入、綁定、解除綁定；連到假的 Google
contract-tests/faces.sh [people|service|real]   # 人臉辨識；連到假的 ai 服務，real 用真的 km-ai 映像檔和開發站的模型
contract-tests/commands.sh                  # 主機上的指令
contract-tests/upgrade.sh                   # 建立和更新資料庫結構：從舊的結構開始，更新後和 Django 相同
contract-tests/ui.sh [測試 …]                # 用真的瀏覽器操作 Vue 前端加 Rust 後端（km 的 tests/ui，加上這裡的人物頁）；不要同時啟動其他容器
contract-tests/image.sh                     # 映像檔可以直接用在 km 的 deploy/nas/compose.yaml
contract-tests/deploy.sh                    # 用 deploy/nas/start.sh 安裝、更新、備份、還原、匯出匯入、重設（CI 也會執行）
contract-tests/addresses.sh                 # 連結本的網址規則：兩萬多個樣本的結果和 Django 相同
```

`accounts.sh` 會在 Rust 版自己的資料庫重建 `rt-` 開頭的測試帳號，並清掉那裡的次數限制；不會動到開發站。重跑以前要重新啟動 Rust 版，否則上一次猜錯密碼的次數還算著。

`documents.sh`、`media.sh`、`comments.sh`、`mistakes.sh`、`linkbooks.sh`、`connect.sh`、`clipper.sh`、`admin.sh`、`messaging.sh`、`backups.sh` 和 `backup-service.sh` 各自用複製出來的資料，可以同時執行；要先建立一次測試帳號，再設定 `KEEP_ACCOUNTS=1`，否則後開始的會讓先開始的登出。

`bench/run.sh` 比較兩個版本的速度和記憶體（約 8 分鐘，先執行 `cargo build --release`）。用暫時複製的資料，測的時候不要執行其他程式。

`BASE_URL` 指定 Rust 版的位址，`REFERENCE_URL` 指定 Django 的位址。`compare.py` 會大量讀取，但不會寫入資料。

## 維護

`km-rust clear-comments` 立刻清理留言的暫存資料；messenger 執行時每小時會自動做一次。

其他指令和 `manage.py` 的相同，名稱用底線或連字號都可以；執行 `km-rust help` 列出全部。常用的：

```bash
km-rust create-hub-admin 使用者名稱 電子郵件            # 建立第一個管理員
km-rust reset-hub-mfa 電子郵件 --reason 原因            # 手機和復原碼都遺失時，關閉雙因素驗證
km-rust check-document-storage [--quarantine]        # 比對資料庫和實際的檔案
```

`km-rust backup create|list|space|info|delete|check|adopt` 和 `manage.py backup` 的用法、輸出和結束碼相同。

## 進度

- [x] 1. 公開站：文章、搜尋、集合、精選、熱門、瀏覽計數、`/articles/` 入口頁
- [x] 2. 登入、session、CSRF、權限、雙因素驗證、成員管理、首次設定
- [x] 3. 文件（Markdown、HTML、PDF）、版本、集合與標籤、回收桶、會員閱讀、發布管理
- [x] 4. 圖片、影片、HTML 預覽
- [x] 5. 留言、錯題本、連結本、AI 工具連線（OAuth、MCP）、網頁剪藏
- [x] 6. 網站設定、管理中心、Telegram、備份與還原

## 已知的差異

- 次數限制放在記憶體，重新啟動後歸零（Django 版放在資料庫）。
- `/api/` 底下找不到網址時，HTML 外觀比較簡單；`OPTIONS` 回 405，不提供 Django REST framework 的說明。
- 人臉辨識讀不到圖片時，失敗的原因用中文寫（「找不到檔案」「檔案已損壞」），Django 版是 Python 的錯誤名稱。
- 雙因素驗證頁會顯示啟用日期和上次使用的時間；Django 版的範本取錯欄位，這兩項一直是空的。
- 所有帳號頁面都不讓瀏覽器快取；Django 版只有一部分頁面這樣做。
- 每日瀏覽數以 America/Chicago 換日，和 Django 版目前的行為相同（它沒有設定 `TIME_ZONE`）。
- 先檢查權限才接收內容：沒有權限的人送出格式錯誤的內容時得到 403，Django 版會先解析，得到 400。
- 圖片用不同的編碼器重新編碼，所以同一張圖片在兩邊存下來的位元組、`size` 和 `sha256` 不同，格式、尺寸、拍攝時間和動畫的時間相同。同一張圖片先後從兩邊上傳到同一份文件時，會被當成兩張。
- 內容損壞的 PNG（檢查碼不對）會被拒絕；Django 版只要讀得到像素就會接受。
- 影片和 Django 版一樣只回 `X-Accel-Redirect`，要經過 Nginx 才會真的送出內容；Nginx 要能讀 `videos/`。
- 只收到一半的影片放在 `staging/`，不在 `videos/`；當機留下的檔案同樣在 24 小時後清掉。
- 公開留言取得代號的網址，id 格式錯誤而且方法不對時回 405，Django 版回 404。
- 換權杖時網址帶了查詢參數的錯誤回應多了 `Cache-Control: no-store`；拒絕的網頁一律不讓瀏覽器快取。
- 一個連線勾選的書依加入的順序列出；Django 版沒有規定順序。
- 網頁剪藏的連線依加入的時間列出；Django 版的順序不固定。
- 內容超過 2.5 MB 的 JSON 回 413 和說明，Django 版回 400 的網頁。
- 刪除剪藏的連線時，還沒收藏完的圖片檔案會一起刪掉；Django 版會留在 `staging/`。
- 可以更新 2026-12-01（第一版備份功能）之後的資料庫和備份；更早的會拒絕，要先用 Django 版更新一次。
- 隔離區 `quarantine/` 只有執行程式的帳號能讀；Django 版的資料夾其他人也能列出檔名。
- 沒有預期到的錯誤（例如沒有權限寫入），說明文字的細節和 Django 版不同。
- 篩選操作紀錄時，同時指定成員和文件類的分類會得到空的列表；Django 版會出現 500。
- 送出訊息時 Bot token 剛好失效，messenger 會留著訊息等恢復；Django 版的服務會結束，靠 Docker 重新啟動。
