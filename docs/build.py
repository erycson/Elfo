#!/usr/bin/env python3
"""Builds the Elfo documentation site (static HTML, ready for GitHub Pages).

    python docs/build.py            # writes docs/_site
    python -m pip install markdown       # the only dependency

Sources: docs/content/<lang>/<NN-slug>.md, one folder per language (en, pt, es, zh), the
same file names in every language. Each file starts with a front matter block:

    ---
    title: Page title
    section: Section name shown in the sidebar
    ---

The numeric prefix of the file name gives the order; the page URL is /<lang>/<slug>/.
/<lang>/ is the landing page, whose texts are in home.py.
"""
import html
import os
import re
import shutil
import sys
from pathlib import Path

import markdown

from home import HOME, ICONS, LOGO, NAV, TERMINAL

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


def version():
    cargo = (ROOT.parent / "Cargo.toml").read_text(encoding="utf-8")
    return re.search(r'^version\s*=\s*"([^"]+)"', cargo, re.M).group(1)


# Set by GitHub Actions; the GitHub button and the `cargo install` command only exist with it,
# so a local build never shows an address that may not exist.
REPO = os.environ.get("GITHUB_REPOSITORY", "")


def header(lang, pre, langs, search=None):
    """Top bar shared by the landing page and the documentation. `pre` leads to /<lang>/."""
    n = NAV[lang]
    nav = "".join(f'<a href="{pre}{slug}/">{n[key]}</a>' for slug, key in
                  [("overview", "docs"), ("how-it-works", "arch"), ("compatibility", "compat")])
    box = f'<input id="q" type="search" placeholder="{search}" autocomplete="off">' if search else ""
    github = f'<a class="btn" href="https://github.com/{REPO}">GitHub</a>' if REPO else ""
    return (f'<header><div class="bar"><a class="brand" href="{pre or "./"}">{LOGO} Elfo</a><nav class="top">{nav}</nav>'
            f'<div class="right">{box}<span class="langs">{langs}</span>{github}'
            f'<a class="btn" href="{pre}install/">{n["install"]}</a><span class="ver">v{version()}</span></div></div></header>')


def lang_links(current, path):
    return " ".join(f'<a href="{path(c)}"{" class=on" if c == current else ""}>{html.escape(n)}</a>'
                    for c, n, _, _ in LANGS)


def landing(lang):
    t = HOME[lang]
    command = f"cargo install --git https://github.com/{REPO}" if REPO else "cargo build --release"
    cards = "".join(
        f'<div class="card"><svg viewBox="0 0 24 24" width="34" height="34" fill="none" stroke="currentColor" '
        f'stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{icon}</svg>'
        f'<h3>{title}</h3><p>{text}</p></div>' for icon, (title, text) in zip(ICONS, t["cards"]))
    facts = "".join(f"<span>{f}</span>" for f in t["facts"])
    return f"""<!doctype html>
<html lang="{lang}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Elfo · {t["title"]}</title><meta name="description" content="{html.escape(t["lead"])}">
<link rel="stylesheet" href="../style.css"></head>
<body class="home">
{header(lang, "", lang_links(lang, lambda c: f"../{c}/"))}
<section class="hero"><div class="bar">
<div><span class="badge"><b>[ Rust ]</b> {t["badge"]}</span>
<h1>{t["h1"]}</h1>
<p class="lead">{t["lead"]}</p>
<div class="actions"><button class="install" data-copy="{command}" title="{t["copy"]}">{t["cargo"]} <code>{command}</code> <span>&#10697;</span></button>
<a class="btn big" href="overview/">{t["read"]} &rarr;</a></div></div>
<div class="term"><div class="tab"><span>Windows Terminal</span><em>&#8212; &#9633; &#10005;</em></div><pre>{TERMINAL}</pre></div>
</div></section>
<section class="cards"><div class="bar">{cards}</div></section>
<footer><div class="facts">{facts}</div></footer>
<script src="../site.js"></script>
</body></html>"""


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
    for code, _name, _doc, search in LANGS:
        plist = all_pages[code]
        ui = UI[code]
        for i, p in enumerate(plist):
            body, toks = render(p)
            body = fix_links(body, code)
            langs = lang_links(code, lambda c: f'../../{c}/{p["slug"]}/')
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
{header(code, "../", langs, search)}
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
        (OUT / code / "index.html").write_text(landing(code), encoding="utf-8")
    import json
    (OUT / "search.json").write_text(json.dumps(index, ensure_ascii=False), encoding="utf-8")
    (OUT / "index.html").write_text("""<!doctype html><meta charset="utf-8"><script>
var l=(navigator.language||'en').slice(0,2);location.replace((['pt','es','zh'].indexOf(l)>=0?l:'en')+'/');
</script><a href="en/">English</a> · <a href="pt/">Português</a> · <a href="es/">Español</a> · <a href="zh/">中文</a>""", encoding="utf-8")
    print(f"built {sum(len(v) for v in all_pages.values())} pages in {OUT}")


if __name__ == "__main__":
    build()
