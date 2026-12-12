#!/usr/bin/env python3
"""Builds the Elfo documentation site (static HTML, ready for GitHub Pages).

    python docs-site/build.py            # writes docs-site/_site
    python -m pip install markdown       # the only dependency

Sources: docs-site/content/<lang>/<NN-slug>.md, one folder per language (en, pt, es, zh), the
same file names in every language. Each file starts with a front matter block:

    ---
    title: Page title
    section: Section name shown in the sidebar
    ---

The numeric prefix of the file name gives the order; the page URL is /<lang>/<slug>/.
"""
import html
import re
import shutil
import sys
from pathlib import Path

import markdown

ROOT = Path(__file__).parent
CONTENT = ROOT / "content"
OUT = ROOT / "_site"
LANGS = [
    ("en", "English", "Documentation", "Search"),
    ("pt", "Português", "Documentação", "Buscar"),
    ("es", "Español", "Documentación", "Buscar"),
    ("zh", "中文", "文档", "搜索"),
]
UI = {
    "en": {"prev": "Previous", "next": "Next", "toc": "On this page", "home": "Home"},
    "pt": {"prev": "Anterior", "next": "Próxima", "toc": "Nesta página", "home": "Início"},
    "es": {"prev": "Anterior", "next": "Siguiente", "toc": "En esta página", "home": "Inicio"},
    "zh": {"prev": "上一页", "next": "下一页", "toc": "本页内容", "home": "首页"},
}


def parse(path):
    text = path.read_text(encoding="utf-8")
    meta = {}
    m = re.match(r"---\r?\n(.*?)\r?\n---\r?\n", text, re.S)
    if m:
        for line in m.group(1).splitlines():
            k, _, v = line.partition(":")
            meta[k.strip()] = v.strip()
        text = text[m.end():]
    return meta, text


def pages(lang):
    out = []
    for f in sorted((CONTENT / lang).glob("*.md")):
        n, _, slug = f.stem.partition("-")
        meta, body = parse(f)
        out.append({"slug": slug, "file": f.name, "title": meta.get("title", slug),
                    "section": meta.get("section", ""), "body": body})
    return out


def render(page):
    md = markdown.Markdown(extensions=["tables", "fenced_code", "toc", "admonition", "attr_list"],
                           extension_configs={"toc": {"toc_depth": "2-3", "permalink": False}})
    body = md.convert(page["body"])
    return body, md.toc_tokens


def fix_links(body, lang):
    # [text](other-page.md) -> /lang/other-page/
    def repl(m):
        target = m.group(1)
        frag = m.group(2) or ""
        slug = re.sub(r"^\d+-", "", target)
        return f'href="../{slug}/{frag}"'
    return re.sub(r'href="(?:\./)?([\w\-]+)\.md(#[\w\-]+)?"', repl, body)


def sidebar(lang, plist, current):
    out, last = [], None
    for p in plist:
        if p["section"] != last:
            if last is not None:
                out.append("</ul>")
            out.append(f'<h4>{html.escape(p["section"])}</h4><ul>')
            last = p["section"]
        cls = ' class="active"' if p is current else ""
        out.append(f'<li><a{cls} href="../{p["slug"]}/">{html.escape(p["title"])}</a></li>')
    out.append("</ul>")
    return "\n".join(out)


def toc_html(tokens, label):
    if not tokens:
        return ""
    def walk(ts):
        s = "<ul>"
        for t in ts:
            s += f'<li><a href="#{t["id"]}">{html.escape(t["name"])}</a>'
            if t["children"]:
                s += walk(t["children"])
            s += "</li>"
        return s + "</ul>"
    flat = []
    for t in tokens:
        flat.append(t)
    return f'<div class="toc"><h5>{label}</h5>{walk(flat)}</div>'


def build():
    if OUT.exists():
        shutil.rmtree(OUT)
    OUT.mkdir(parents=True)
    css = (ROOT / "style.css").read_text(encoding="utf-8")
    js = (ROOT / "site.js").read_text(encoding="utf-8")
    (OUT / "style.css").write_text(css, encoding="utf-8")
    (OUT / "site.js").write_text(js, encoding="utf-8")
    (OUT / ".nojekyll").write_text("")
    all_pages = {l[0]: pages(l[0]) for l in LANGS}
    base = [p["slug"] for p in all_pages["en"]]
    for code, name, _doc, _s in LANGS:
        got = [p["slug"] for p in all_pages[code]]
        if got != base:
            sys.exit(f"{code}: pages differ from en: {set(base) ^ set(got)}")
    index = []
    for code, name, doc, search in LANGS:
        plist = all_pages[code]
        ui = UI[code]
        for i, p in enumerate(plist):
            body, toks = render(p)
            body = fix_links(body, code)
            langs = " ".join(
                f'<a href="../../{c}/{p["slug"]}/"{" class=on" if c == code else ""}>{html.escape(n)}</a>'
                for c, n, _, _ in LANGS)
            prev = plist[i - 1] if i else None
            nxt = plist[i + 1] if i + 1 < len(plist) else None
            nav = '<div class="pn">'
            nav += f'<a class="p" href="../{prev["slug"]}/">&larr; {ui["prev"]}<br><b>{html.escape(prev["title"])}</b></a>' if prev else "<span></span>"
            nav += f'<a class="n" href="../{nxt["slug"]}/">{ui["next"]} &rarr;<br><b>{html.escape(nxt["title"])}</b></a>' if nxt else "<span></span>"
            nav += "</div>"
            page = f"""<!doctype html>
<html lang="{code}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{html.escape(p["title"])} · Elfo</title>
<link rel="stylesheet" href="../../style.css"></head>
<body>
<header><a class="brand" href="../{plist[0]["slug"]}/">Elfo <span>{doc}</span></a>
<input id="q" type="search" placeholder="{search}" autocomplete="off"><div class="langs">{langs}</div></header>
<div class="wrap"><nav class="side">{sidebar(code, plist, p)}</nav>
<main><article>{body}</article>{nav}</main>
<aside>{toc_html(toks, ui["toc"])}</aside></div>
<div id="results" hidden></div>
<script>window.ELFO_LANG="{code}";</script><script src="../../site.js"></script>
</body></html>"""
            d = OUT / code / p["slug"]
            d.mkdir(parents=True, exist_ok=True)
            (d / "index.html").write_text(page, encoding="utf-8")
            text = re.sub(r"<[^>]+>", " ", body)
            index.append({"l": code, "u": f"{code}/{p['slug']}/", "t": p["title"],
                          "x": re.sub(r"\s+", " ", html.unescape(text))[:6000]})
        (OUT / code / "index.html").write_text(
            f'<!doctype html><meta http-equiv="refresh" content="0;url={plist[0]["slug"]}/">', encoding="utf-8")
    import json
    (OUT / "search.json").write_text(json.dumps(index, ensure_ascii=False), encoding="utf-8")
    (OUT / "index.html").write_text("""<!doctype html><meta charset="utf-8"><script>
var l=(navigator.language||'en').slice(0,2);location.replace((['pt','es','zh'].indexOf(l)>=0?l:'en')+'/');
</script><a href="en/">English</a> · <a href="pt/">Português</a> · <a href="es/">Español</a> · <a href="zh/">中文</a>""", encoding="utf-8")
    print(f"built {sum(len(v) for v in all_pages.values())} pages in {OUT}")


if __name__ == "__main__":
    build()
