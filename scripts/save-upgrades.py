# 由 save-upgrades.sh 在 Django 裡執行，不會改動資料庫。
import io
import pathlib

from django.core.management import call_command
from django.db import connection
from django.db.migrations.loader import MigrationLoader

# 第一版備份功能（2026-12-01）就有的遷移。
FIRST = {"documents": 26, "users": 3, "backups": 1}
OURS = {"backups", "clipper", "comments", "documents", "faces", "linkbooks", "messaging", "mistakes", "users"}
PYTHON = "-- THIS OPERATION CANNOT BE WRITTEN AS SQL"


def write():
    graph = MigrationLoader(connection).graph
    plan = []
    for leaf in sorted(graph.leaf_nodes()):
        plan += [node for node in graph.forwards_plan(leaf) if node not in plan]
    for app, name in plan:
        if app not in OURS or int(name[:4]) <= FIRST.get(app, 0):
            continue
        assert graph.nodes[app, name].atomic, name
        out = io.StringIO()
        call_command("sqlmigrate", app, name, stdout=out, no_color=True)
        lines = [line for line in out.getvalue().splitlines() if line not in ("BEGIN;", "COMMIT;")]
        by_hand = pathlib.Path(f"/upgrades/{app}.{name}.sql")
        assert lines.count(PYTHON) == by_hand.exists(), f"{app}.{name}：RunPython 和 upgrades/ 的檔案對不起來"
        text = "\n".join(by_hand.read_text().strip() if line == PYTHON else line for line in lines if line == PYTHON or not line.startswith("--"))
        print(f"-- 遷移 {app}.{name}\n{text}")


write()
