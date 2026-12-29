"""把 km 的 Django 帳號頁範本轉成 MiniJinja 的寫法（templates/）。km 的範本有修改時重跑一次。"""
import pathlib
import re

root = pathlib.Path(__file__).resolve().parents[1]
source, target = root.parent / "km/backend/users/templates", root / "templates"
URLS = {
    "account_login": "/accounts/login/", "account_logout": "/accounts/logout/", "account_reset_password": "/accounts/password/reset/",
    "account_reauthenticate": "/accounts/reauthenticate/", "mfa_index": "/accounts/2fa/", "mfa_reauthenticate": "/accounts/2fa/reauthenticate/",
    "mfa_activate_totp": "/accounts/2fa/totp/activate/", "mfa_deactivate_totp": "/accounts/2fa/totp/deactivate/",
    "mfa_regenerate_recovery": "/accounts/2fa/recovery-codes/regenerate/", "google_connect": "/accounts/google/connect/",
}
RULES = [
    (r"\{% load [^%]*%\}|\{% get_providers as providers %\}|\{% recovery_left request.user as left %\}", ""),
    (r"\{% url '(\w+)' %\}", lambda m: URLS[m[1]]),
    (r"\{% provider_login_url 'google' %\}", "/accounts/google/login/"),
    (r"\{% csrf_token %\}", "{{ csrf_input }}"),
    (r"\{% reauth_purpose %\}", "{{ purpose }}"),
    (r"\{\{ (form\.(?:login|password|password1|password2|email|remember)|field) \}\}", r"{{ \1.html }}"),
    (r"\{\{ ((?:form\.\w+|field))\.errors \}\}", r"{{ \1.errors_html }}"),
    (r'\|date:("[^"]*")', r"|date(\1)"),
    (r"\{\{ field.help_text\|safe \}\}", "{{ field.help_text }}"),
    (r"forloop\.counter", "loop.index"),
    (r"form\.as_p", "form.as_p"),
]
for path in sorted(source.rglob("*.html")):
    text = path.read_text(encoding="utf-8")
    for pattern, replacement in RULES:
        text = re.sub(pattern, replacement, text)
    out = target / path.relative_to(source)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(text, encoding="utf-8")
