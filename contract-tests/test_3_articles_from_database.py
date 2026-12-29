"""第 3 步：從資料庫讀出來的文章列表與內容。"""
import unittest
import uuid

from client import REFERENCE_URL, get

LIST = "/api/public/articles/"
ARTICLE = {
    "title", "format", "body", "image_sizes", "presentation", "gallery_layout", "linked_documents",
    "published_at", "reading_minutes", "collection", "path", "siblings", "interactive",
}


def ids(body):
    return [card["document_id"] for card in body["results"]]


def every_page(**params):
    first = get(LIST, **params)[2]
    return [first] + [get(LIST, page=n, **params)[2] for n in range(2, first["pages"] + 1)]


class Lists(unittest.TestCase):
    def test_pages_hold_every_article_once(self):
        pages = every_page()
        found = [pk for page in pages for pk in ids(page)]
        self.assertEqual(len(found), pages[0]["count"])
        self.assertEqual(len(set(found)), len(found))

    def test_newest_first(self):
        times = [card["published_at"] for page in every_page() for card in page["results"]]
        self.assertEqual(times, sorted(times, reverse=True))

    def test_odd_page_numbers(self):
        pages = get(LIST)[2]["pages"]
        for asked, answered in (("abc", 1), ("999999", pages), ("0", pages), ("-1", pages)):
            with self.subTest(page=asked):
                status, _, body = get(LIST, page=asked)
                self.assertEqual((status, body["page"]), (200, answered))

    def test_kinds_do_not_overlap(self):
        albums = {pk for page in every_page(kind="album") for pk in ids(page)}
        articles = {pk for page in every_page(kind="article") for pk in ids(page)}
        everything = {pk for page in every_page() for pk in ids(page)}
        self.assertFalse(albums & articles)
        self.assertLessEqual(albums | articles, everything)

    def test_collection_includes_its_subcollections(self):
        cards = [card for page in every_page() for card in page["results"]]
        roots = {card["path"][0]["id"] for card in cards if card["path"]}
        for root in roots:
            with self.subTest(collection=root):
                expected = {c["document_id"] for c in cards if any(step["id"] == root for step in c["path"])}
                found = {pk for page in every_page(collection=root) for pk in ids(page)}
                self.assertEqual(found, expected)

    def test_bad_collection(self):
        self.assertEqual(get(LIST, collection="not-a-uuid")[0], 400)

    def test_unknown_collection_is_empty(self):
        status, _, body = get(LIST, collection=str(uuid.UUID(int=0)))
        self.assertEqual((status, body), (200, {"results": [], "page": 1, "pages": 1, "count": 0}))


class Articles(unittest.TestCase):
    def test_every_listed_article_opens(self):
        for card in (card for page in every_page() for card in page["results"]):
            with self.subTest(title=card["title"]):
                status, _, body = get(f"{LIST}{card['document_id']}/")
                self.assertEqual(status, 200)
                self.assertEqual(set(body), ARTICLE)
                for field in ("title", "format", "published_at", "reading_minutes", "collection", "path"):
                    self.assertEqual(body[field], card[field], field)

    def test_unknown_article(self):
        status, _, body = get(f"{LIST}{uuid.UUID(int=0)}/")
        self.assertEqual(status, 404)
        self.assertIn("detail", body)


@unittest.skipUnless(REFERENCE_URL, "沒有設定 REFERENCE_URL")
class SameAsReference(unittest.TestCase):
    """和 Django 的回應逐項相同。"""
    maxDiff = 2000

    def same(self, path, **params):
        with self.subTest(path=path, **params):
            mine, theirs = get(path, **params), get(path, base=REFERENCE_URL, **params)
            self.assertEqual((mine[0], mine[2]), (theirs[0], theirs[2]))
            return theirs[2]

    def test_lists_and_articles(self):
        for number in range(1, get(LIST, base=REFERENCE_URL)[2]["pages"] + 1):
            for card in self.same(LIST, page=number)["results"]:
                self.same(f"{LIST}{card['document_id']}/")
        for kind in ("article", "album"):
            self.same(LIST, kind=kind)
