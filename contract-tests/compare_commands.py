"""主機上的指令：輸出、結束碼、資料庫和檔案都要相同。由 commands.sh 執行。"""
import os
import re
import subprocess
import sys

from pair import FILES, Side, both, sql


class Host(Side):
    def __init__(self, base):
        super().__init__(base)
        self.files = FILES / self.folder / "documents"

    def run(self, name, *arguments, typed=""):
        if self.folder == "django":
            command, env = ["docker", "exec", "-i", "km-rust-commands-django", "python", "manage.py", name, *arguments], None
        else:
            command = [os.environ["KM_BINARY"], name.replace("_", "-"), *arguments]
            env = {**os.environ, "DOCUMENT_STORAGE": str(self.files), "STATE_DIR": str(FILES / "rust/state"),
                   "DATABASE_URL": f"postgres://hub:{os.environ['POSTGRES_PASSWORD']}@127.0.0.1:15433/{self.database}"}
        done = subprocess.run(command, env=env, input=typed, capture_output=True, text=True, start_new_session=True)
        errors = [line for line in done.stderr.splitlines() if not re.search(r"getpass|GetPassWarning|may be echoed|passwd = |^INFO|檔案檢查", line)]
        errors = [re.sub(r"^(Password: |Confirm password: )+|^CommandError: ", "", line) for line in errors]
        said = done.stdout.splitlines()
        # 程式的記錄不是指令的輸出。
        said = [line for line in said if not line.startswith("已清掉")]
        text = f"{done.returncode} {said} {[line for line in errors if line]}"
        self.steps.append((f"{name} {self.plain(str(arguments))}", self.plain(text)))

    def stored(self):
        # Django 版建立的 quarantine/ 其他人也能列出檔名；Rust 版只有自己能讀。
        return [re.sub(r"^(quarantine\S*) 0o\d+ folder", r"\1 folder", row) for row in super().stored()]


def accounts(side):
    reason = ("--reason", "本人在櫃台確認過")
    side.run("reset_hub_mfa", "rt-editor@example.com", "--reason", " ab ")
    side.run("reset_hub_mfa", "nobody@example.com", *reason)
    side.run("reset_hub_mfa", "rt-editor@example.com", *reason)
    sql(side.database, "INSERT INTO mfa_authenticator (type, data, user_id, created_at) SELECT kind, '{}', id, now() FROM users_user, unnest(ARRAY['totp', 'recovery_codes']) kind WHERE username = 'rt-editor'")
    side.run("reset_hub_mfa", " RT-Editor@Example.com ", *reason)
    side.run("reset_hub_mfa", "rt-editor@example.com", *reason)

    good = "Rust-test-7391\n" * 2
    side.run("create_hub_admin", "chief", "chief@example.com", typed=good)
    sql(side.database, "UPDATE users_user SET is_active = false WHERE role = 'admin'")
    for name, mail, typed in [("a b", "chief@example.com", good), ("chief", "nope", good), ("", "", good), ("x" * 151, "chief@example.com", good), ("rt-editor", "RT-viewer@example.com", good),
                              ("chief", "chief@example.com", "one-word-7\nanother-7\n"), ("chief", "chief@example.com", "123\n123\n"), ("chief", "chief@example.com", "chief@example\n" * 2)]:
        side.run("create_hub_admin", name, mail, typed=typed)
    side.run("create_hub_admin", "chief", "Chief@Example.com", typed=good)
    side.run("create_hub_admin", "second", "second@example.com", typed=good)
    # 建立的帳號真的可以登入。
    from browser import Browser
    browser = Browser(side.base, "192.0.2.9")
    browser.get("/accounts/login/")
    answer = browser.form("/accounts/login/", login="chief@example.com", password="Rust-test-7391")
    side.steps.append(("新管理員登入", f"{answer.status} {answer.location}"))


def files(side):
    side.run("check_document_storage")
    side.run("check_links")
    side.run("finish_document_deletions")
    side.run("index_document_search")
    # 每邊相同的檔案和資料。
    version = sql(side.database, "SELECT path FROM documents_version ORDER BY path LIMIT 1").strip()
    kept = (side.files / version).read_bytes()
    extra = (side.files / version).with_name("extra.md")
    extra.write_bytes(b"extra")
    side.run("check_document_storage")
    side.run("check_document_storage", "--quarantine")
    extra.write_bytes(b"extra")
    side.run("check_document_storage", "--quarantine")
    extra.unlink()
    (side.files / version).unlink()
    side.run("check_document_storage")
    (side.files / version).write_bytes(kept)
    (side.files / version).chmod(0o600)
    sql(side.database, "UPDATE documents_version SET search_text = NULL WHERE id IN (SELECT current_version_id FROM documents_document ORDER BY id LIMIT 5)")
    side.run("index_document_search")
    document = sql(side.database, "SELECT id FROM documents_document WHERE format = 'md' ORDER BY id LIMIT 1").strip()
    sql(side.database, f"""INSERT INTO documents_documentimage (id, document_id, format, size, sha256, width, height, uploaded_at, created_at)
        VALUES ('11111111-1111-1111-1111-111111111111', '{document}', 'png', 5, repeat('a', 64), 1, 1, now() - interval '2 days', now() - interval '2 days')""")
    (side.files / "images" / document).mkdir(parents=True, exist_ok=True)
    (side.files / "images" / document / "11111111-1111-1111-1111-111111111111.png").write_bytes(b"12345")
    side.run("collect_unused_images", "--dry-run")
    side.run("collect_unused_images")
    side.run("collect_unused_images")


sys.exit(both(Host, accounts, files)[2] > 0)
