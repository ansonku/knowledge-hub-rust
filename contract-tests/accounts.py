"""建立測試帳號（只能在 Rust 版自己的資料庫）。由測試用的 Django 執行：見 accounts.sh。"""
from allauth.account.models import EmailAddress
from allauth.mfa.models import Authenticator
from django.contrib.sessions.models import Session
from django.core.cache import cache
from users.models import AuditLog, User

PASSWORD = "Rust-test-7391"
names = ["rt-admin", "rt-admin2", "rt-editor", "rt-locked", "rt-viewer", "rt-off"]
old = User.objects.filter(username__startswith="rt-")
AuditLog.objects.filter(target__in=old).delete()
EmailAddress.objects.filter(user__in=old).delete()
Authenticator.objects.filter(user__in=old).delete()
old.delete()
cache.clear()
for name in names:
    role = "admin" if "admin" in name else "editor" if "editor" in name else "viewer"
    user = User(username=name, email=f"{name}@example.com", role=role, display_name=f"測試 {name}", is_active=name != "rt-off")
    user.set_password(PASSWORD)
    user.save()
    EmailAddress.objects.create(user=user, email=user.email, primary=True, verified=True)
print("ok", User.objects.count())
