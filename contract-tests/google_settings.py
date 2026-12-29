"""比對 Google 登入時 Django 用的設定：換權杖時連到假的 Google。"""
from hub.settings import *  # noqa: F403

SOCIALACCOUNT_PROVIDERS["google"]["ACCESS_TOKEN_URL"] = "http://km-rust-google-fake:8000/token"  # noqa: F405
