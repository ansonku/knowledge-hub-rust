"""第 2 步：文章列表的格式。固定的假文章也能通過，不需要資料庫。"""
import re
import unittest
import uuid

from client import get

TIME = re.compile(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{6})?Z$")
CARD = {"path", "document_id", "title", "format", "published_at", "excerpt", "reading_minutes", "collection"}


class ArticleList(unittest.TestCase):
    def setUp(self):
        self.status, self.headers, self.body = get("/api/public/articles/")
        self.assertEqual(self.status, 200)

    def test_page_fields(self):
        self.assertEqual(self.headers.get_content_type(), "application/json")
        self.assertEqual(set(self.body), {"results", "page", "pages", "count"})
        self.assertEqual(self.body["page"], 1)
        self.assertGreaterEqual(self.body["pages"], 1)
        self.assertLessEqual(len(self.body["results"]), 20)

    def test_has_an_article(self):
        self.assertTrue(self.body["results"], "至少要有一篇文章，其他檢查才有意義")

    def test_cards(self):
        for card in self.body["results"]:
            with self.subTest(title=card.get("title")):
                # 相簿另外會有 cover。
                self.assertEqual(set(card) - {"cover"}, CARD)
                uuid.UUID(card["document_id"])
                self.assertIsInstance(card["title"], str)
                self.assertIsInstance(card["excerpt"], str)
                self.assertLessEqual(len(card["excerpt"]), 121)
                self.assertRegex(card["published_at"], TIME)
                self.assertGreaterEqual(card["reading_minutes"], 1)

    def test_collection_is_the_end_of_the_path(self):
        for card in self.body["results"]:
            with self.subTest(title=card.get("title")):
                for step in card["path"]:
                    self.assertEqual(set(step), {"id", "name", "color"})
                self.assertEqual(card["collection"], card["path"][-1] if card["path"] else None)

    def test_not_cached(self):
        self.assertIn("no-store", self.headers.get("Cache-Control", ""))
