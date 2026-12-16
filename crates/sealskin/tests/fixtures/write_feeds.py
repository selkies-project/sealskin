"""Write feeds as sites serve them, broken or in another encoding, and what the Python server reads of each, for the Rust server's tests.

The Python server reads an RSS or Atom feed with lxml's recovering parser
(`widgets.parse_feed`), so a feed with a stray `&`, an HTML entity, a tag left
open, a cut-off end, or a declared encoding other than UTF-8 still shows its
entries. `feeds/recovered.json` holds each document (base64) and the entries
`parse_feed` returns for it, or the error it raises: hand-written breakages,
every encoding a declaration or byte order mark names here, and one RSS and one
Atom feed cut at every seventh byte. Run from the repository root with the
server's Python: `python crates/sealskin/tests/fixtures/write_feeds.py`.
"""

import base64
import json
import os
import sys

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "feeds")
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "..", "..", "..", "..", "server"))

from app import widgets  # noqa: E402

RSS = (
    '<?xml version="1.0" encoding="UTF-8"?>\n<rss version="2.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><channel>'
    "<title>News &amp; notes</title><link>https://news.example/</link>"
    "<item><title>First <![CDATA[story]]></title><link>https://news.example/1</link>"
    "<pubDate>Wed, 16 Dec 2026 10:00:00 +0000</pubDate></item>"
    "<item><title>Second &lt;one&gt;</title><link>https://news.example/2?a=1&amp;b=2</link>"
    "<dc:date>2026-12-15T09:30:00Z</dc:date></item>"
    "<!-- a comment --><item><title>Third</title><link>https://news.example/3</link></item></channel></rss>\n"
)
ATOM = (
    '<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom"><title type="text">Log</title>'
    '<entry><title>One</title><link rel="alternate" href="https://log.example/1"/><updated>2026-12-16T10:00:00Z</updated></entry>'
    '<entry><title type="html">Two &amp; more</title><link href="https://log.example/2"/><published>2026-12-14T00:00:00+01:00</published></entry>'
    "</feed>"
)


def rss(title, items, declaration=""):
    """An RSS feed of `items` (title, link) under `title`, its text left as given."""
    body = "".join(f"<item><title>{name}</title><link>{link}</link></item>" for name, link in items)
    return f"{declaration}<rss><channel><title>{title}</title>{body}</channel></rss>"


def broken():
    """Feeds broken in the ways sites break them, and in ways libxml2's recovery treats apart."""
    cases = {
        "stray ampersands": rss("A & B", [("Tom & Jerry", "https://x.example/?a=1&b=2")]),
        "html entities": rss("A&nbsp;B", [("caf&eacute; &copy; x", "https://x.example/")]),
        "an html entity, then predefined ones": rss("T", [("&amp; &nbsp; &amp; &lt;", "https://x.example/&amp;")]),
        "a predefined entity without its semicolon": rss("T", [("A &amp B", "https://x.example/")]),
        "character references": rss("T", [("&#65;&#x42; &#0; &#; &#x110000; &#233;", "https://x.example/")]),
        "a less-than sign in text": rss("a < b", [("x <1 <- y", "https://x.example/")]),
        "a tag closed by another name": rss("T", [("one</b>", "https://x.example/1")]),
        "a tag never closed": rss("T", [("<b>bold", "https://x.example/1"), ("two", "https://x.example/2")]),
        "an unquoted attribute": '<feed xmlns="http://www.w3.org/2005/Atom"><title>T</title><entry><title>e</title><link href=https://x.example/ /></entry></feed>',
        "an attribute twice": '<feed xmlns="http://www.w3.org/2005/Atom"><title>T</title><entry><title>e</title><link href="https://x.example/a" href="https://x.example/b"/></entry></feed>',
        "entities in attributes": '<feed xmlns="http://www.w3.org/2005/Atom"><title>T&nbsp;</title><entry><title>e</title><link href="https://x.example/?a=1&amp;b=2&nbsp;"/></entry></feed>',
        "a declared entity": '<!DOCTYPE rss [<!ENTITY site "Example">]>' + rss("&site; news", [("on &site;", "https://x.example/")]),
        "control characters": rss("A\x01B", [("x\x0c &amp;", "https://x.example/")]),
        "a comment and a processing instruction in a title": rss("A<!-- c -->B", [("x<?pi y?>z", "https://x.example/")]),
        "junk after the feed": rss("T", [("x", "https://x.example/")]) + "<p>junk</p>&amp;",
        "text before the feed": "hello" + rss("T", [("x", "https://x.example/")]),
        "an end tag before the feed": "</x>" + rss("T", [("x", "https://x.example/")]),
        "a doctype inside the feed": rss("T", [("<!DOCTYPE x>&amp;", "https://x.example/")]),
        "a section ']]>' in text": rss("a]]>b", [("x", "https://x.example/")]),
        "a cut comment": rss("T", [("x", "https://x.example/")])[:-30] + "<!-- c",
        "a cut CDATA section": rss("T", [("x", "https://x.example/")])[:-30] + "<![CDATA[y",
        "an undeclared prefix": rss("T", [("x", "https://x.example/")]).replace("</item>", "<dc:date>2026-01-01T00:00:00Z</dc:date></item>"),
        "a declaration that breaks off": '<?xml versio0" encoding="UTF-8"?>' + rss("T &amp; U", [("x", "https://x.example/")]),
        "a declaration with a pseudo-attribute of its own": '<?xml version="1.0" foo="x"?>' + rss("T &amp; U", [("x", "https://x.example/")]),
        "a declaration not followed by a blank": "<?xml]]> " + rss("T", [("x", "https://x.example/")]),
        "an instruction with no name before the feed": "<?=x?>" + rss("T", [("x", "https://x.example/")]),
        "a less-than sign in an attribute": '<feed xmlns="http://www.w3.org/2005/Atom"><title>T</title><entry><title>e</title><link href="https://x.example/<b>"/><updated>2026-12-16T10:00:00Z</updated></entry></feed>',
        "a bad character reference in the root's attribute": '<rss version="2&#p;"><channel><title>T</title></channel></rss>',
        "a bad character reference in an attribute": '<feed xmlns="http://www.w3.org/2005/Atom"><title>T</title><entry><title>e</title><link href="https://x.example/&#0;"/><updated>2026-12-16T10:00:00Z</updated></entry></feed>',
        "an unbound prefix inside a title": rss("T", [("a<x:b>c</x:b>d", "https://x.example/")]),
        "an end tag without its >": rss("T", [("x", "https://x.example/")]).replace("</title>", "</title &amp; ", 1),
        "an html page": "<html><body><p>not a feed</p></body></html>",
        "nothing": "",
        "words": "hello world",
    }
    return {name: text.encode() for name, text in cases.items()}


def encodings():
    """One feed in every encoding a declaration or a byte order mark names here, and bytes not of its encoding."""
    text = rss("Café €", [("Jürgen “q”", "https://x.example/")])
    cases = {}
    for label, codec in (
        ("ISO-8859-1", "latin-1"), ("latin1", "latin-1"), ("windows-1252", "cp1252"), ("ISO-8859-15", "iso8859-15"),
    ):
        cases[f"declared {label}"] = rss("Café", [("Jürgen à", "https://x.example/")], f'<?xml version="1.0" encoding="{label}"?>').encode(codec)
    cases["declared windows-1252, its own characters"] = text.replace("<rss>", '<?xml version="1.0" encoding="windows-1252"?><rss>').encode("cp1252")
    cases["declared ISO-8859-1, bytes 0x80 to 0x9f"] = b'<?xml version="1.0" encoding="ISO-8859-1"?><rss><channel><title>a\x80\x93b</title></channel></rss>'
    for label, codec, sample in (
        ("KOI8-R", "koi8-r", "новости"),
        ("windows-1251", "cp1251", "новости"),
        ("Shift_JIS", "shift_jis", "日本語"),
        ("EUC-JP", "euc_jp", "日本語"),
        ("GB2312", "gb2312", "中文"),
        ("Big5", "big5", "中文"),
        ("EUC-KR", "euc_kr", "한국어"),
    ):
        cases[f"declared {label}"] = rss(sample, [(sample, "https://x.example/")], f'<?xml version="1.0" encoding="{label}"?>').encode(codec)
    cases["declared US-ASCII, a byte past it"] = b'<?xml version="1.0" encoding="US-ASCII"?><rss><channel><title>Caf\xe9 x</title><item><title>y</title></item></channel></rss>'
    cases["declared an unknown encoding"] = rss("T", [("x", "https://x.example/")], '<?xml version="1.0" encoding="bogus"?>').encode()
    cases["UTF-8 with a byte order mark"] = b"\xef\xbb\xbf" + text.encode()
    cases["UTF-16 with a byte order mark"] = text.replace("<rss>", '<?xml version="1.0" encoding="UTF-16"?><rss>').encode("utf-16")
    cases["UTF-16BE with a byte order mark"] = b"\xfe\xff" + text.encode("utf-16-be")
    cases["bytes not UTF-8"] = b"<rss><channel><title>Caf\xe9 \xff\xfe x</title><item><title>\xe2\x82 &amp;</title></item></channel></rss>"
    return cases


def cuts():
    """An RSS and an Atom feed cut at every seventh byte."""
    cases = {}
    for name, text in (("rss", RSS), ("atom", ATOM)):
        data = text.encode()
        for end in range(0, len(data), 7):
            cases[f"{name} cut at {end}"] = data[:end]
    return cases


def main():
    """Write what the Python server reads of each feed."""
    os.makedirs(HERE, exist_ok=True)
    out = []
    for name, data in {**broken(), **encodings(), **cuts()}.items():
        try:
            read = {"entries": widgets.parse_feed(data)}
        except widgets.WidgetError as exc:
            read = {"refused": str(exc)}
        except Exception as exc:  # noqa: BLE001
            read = {"error": type(exc).__name__}
        out.append({"name": name, "content": base64.b64encode(data).decode(), **read})
    with open(os.path.join(HERE, "recovered.json"), "w", encoding="utf-8") as handle:
        json.dump(out, handle, indent=1, ensure_ascii=False)
        handle.write("\n")
    print(len(out), sum("entries" in case for case in out))


if __name__ == "__main__":
    main()
