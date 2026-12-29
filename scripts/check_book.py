"""Check internal links and chapter coverage in a locally built mdBook."""

import sys
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urlsplit


class Page(HTMLParser):
    def __init__(self, path):
        super().__init__()
        self.ids = set()
        self.links = []
        self.feed(path.read_text(encoding="utf-8"))
        self.close()

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if attrs.get("id"):
            self.ids.add(attrs["id"])
        if tag == "a" and attrs.get("href"):
            self.links.append(attrs["href"])


def check_book(root):
    pages = {path: Page(path) for path in root.rglob("*.html")}
    source = Path(__file__).resolve().parents[1] / "docs"
    for path in source.rglob("*.md"):
        chapter = path.relative_to(source)
        if chapter.name == "SUMMARY.md":
            continue
        if chapter.name == "README.md":
            chapter = chapter.with_name("index.md")
        if root / chapter.with_suffix(".html") not in pages:
            yield f"{path.name} has no generated page. Check docs/SUMMARY.md"

    for path, page in pages.items():
        for href in page.links:
            url = urlsplit(href)
            if url.scheme or url.netloc:
                continue
            target = (path.parent / unquote(url.path)).resolve() if url.path else path
            if target.is_dir():
                target /= "index.html"
            if not target.is_relative_to(root) or not target.is_file():
                yield f"{path.name} links outside the book or to a missing file: {href}"
            elif url.fragment and target in pages and unquote(url.fragment) not in pages[target].ids:
                yield f"{path.name} links to a missing heading: {href}"


if __name__ == "__main__":
    book = Path(sys.argv[1] if len(sys.argv) > 1 else "book").resolve()
    errors = sorted(set(check_book(book)))
    if errors:
        sys.exit("\n".join(errors))
    print("All chapters and local HTML links resolve.")
