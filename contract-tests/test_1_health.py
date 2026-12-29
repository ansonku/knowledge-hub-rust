"""第 1 步：服務有啟動。"""
import unittest

from client import get


class Health(unittest.TestCase):
    def test_health(self):
        status, headers, body = get("/api/health")
        self.assertEqual(status, 200)
        self.assertEqual(headers.get_content_type(), "application/json")
        self.assertEqual(body, {"status": "ok"})
