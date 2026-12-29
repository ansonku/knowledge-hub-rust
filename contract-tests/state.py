"""列出測試帳號在資料庫裡的結果，兩邊執行同樣的操作後應該相同。由對照用的 Django 執行。"""
import json

from allauth.account.models import EmailAddress
from allauth.mfa.models import Authenticator
from django.contrib.sessions.models import Session
from documents.models import SiteSettings
from users.models import AuditLog, User

users = User.objects.filter(username__startswith="rt-").order_by("username")
site = SiteSettings.current()
print("STATE" + json.dumps({
    "users": [[u.username, u.email, u.display_name, u.role, u.is_active, u.pending_activation, u.session_version, bool(u.last_login),
               u.has_usable_password(), u.check_password("Rust-test-7391"), u.is_staff, u.is_superuser] for u in users],
    "emails": [[e.email, e.verified, e.primary] for e in EmailAddress.objects.filter(user__in=users).order_by("email")],
    "mfa": [[a.user.username, a.type, sorted(a.data), len(a.data["recovery_verifiers"]), bool(a.last_used_at)] for a in Authenticator.objects.filter(user__in=users)],
    "audit": [[a.action, a.target.username, a.actor and a.actor.username, a.metadata] for a in AuditLog.objects.filter(target__in=users).order_by("pk")],
    "site": [site.require_admin_mfa, site.html_run_enabled],
    "sessions": sum(any(s.get_decoded().get("_auth_user_id") == str(u.pk) for u in users) for s in Session.objects.all()),
}, ensure_ascii=False))
