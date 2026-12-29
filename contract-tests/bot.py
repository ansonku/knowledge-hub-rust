"""Telegram 的測試共用的部分：處理一次性的代碼、讀寄出的信、綁定帳號。"""
import email
import email.policy
import os
import re
import subprocess

from compare_media import Media
from pair import FILES, sql


class Bot(Media):
    def __init__(self, base):
        super().__init__(base)
        self.who = "rt-admin"

    def note(self, name, answer):
        # 一次性的代碼和 QR Code 每次都不同，只比開頭；加密後的 token 也是。
        answer.text = re.sub(r'(\?start=)[\w-]{32}"', r'\1CODE"', re.sub(r"(svg\+xml;charset=utf-8,%3Csvg)[^\"]+", r"\1", answer.text))
        return super().note(name, answer)

    def tables(self):
        found = super().tables()
        for name, key in (("messaging_telegramconfig", "token_encrypted"), ("messaging_linkcode", "code_hash")):
            found[name] = [re.sub(rf'"{key}": "[^"]+"', f'"{key}": "X"', row) for row in found[name]]
        # 要送的訊息：順序不比，內容要相同。
        rows = sql(self.database, "SELECT json_build_array(u.username, chat_id, event, summary, text, markup, status, attempts, error) FROM messaging_outbox LEFT JOIN users_user u ON u.id = user_id")
        found["messaging_outbox"] = sorted(self.plain(row) for row in rows.splitlines())
        return found

    def letters(self):
        """寄出的信，舊的在前面。"""
        if self.folder == "django":
            command = ["docker", "exec", f"km-rust-{os.environ['PAIR']}-django", "sh", "-c", "cat $(ls -tr /tmp/hub-mail/*)"]
            raw = subprocess.run(command, capture_output=True, check=True).stdout
        else:
            raw = b"".join(path.read_bytes() for path in sorted((FILES / "rust/mail").iterdir(), key=lambda path: path.stat().st_mtime))
        found = [email.message_from_bytes(part.strip(), policy=email.policy.default) for part in re.split(rb"\r?\n-{79}\r?\n?|(?=^Content-Type: )", raw, flags=re.M) if part.strip()]
        return "\n".join(one.get_content() for one in found)

    def link(self, name, number, bot="bot_one"):
        self.set(f"INSERT INTO messaging_telegramlink (user_id, telegram_user_id, chat_id, display_name, username, bot_username, linked_at, uploads_to, awaiting, uploads_count) "
                 f"SELECT id, {number}, {number}, 'TG {name}', '', '{bot}', now(), 'album', '', 0 FROM users_user WHERE username = '{name}'")
