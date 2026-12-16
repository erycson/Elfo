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
from markdown.extensions.toc import slugify_unicode

from data import APPS, BENCHES, DOCKER, METHOD
from home import HOME, ICONS, LOGO, MORE, NAV, TERMINAL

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
                           extension_configs={"toc": {"toc_depth": "2-3", "permalink": False,
                                                "slugify": slugify_unicode}})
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


# The fonts of the design; Chinese falls back to the system's.
FONTS = ('<link rel="preconnect" href="https://fonts.googleapis.com">'
         '<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>'
         '<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600;700;800'
         '&family=JetBrains+Mono:wght@400;500;600&display=swap">')


def header(lang, pre, search=None, path=None, side=""):
    """Top bar shared by the landing page and the documentation, and the side menu that takes the
    place of the links on narrow screens. `pre` leads to /<lang>/; `path(code)` is this page in
    another language; `side` is the documentation's table of contents."""
    n = NAV[lang]
    nav = "".join(f'<a href="{pre}{slug}/">{n[key]}</a>' for slug, key in
                  [("overview", "docs"), ("how-it-works", "arch"), ("compatibility", "compat")])
    if BENCHES:
        # From a page, `pre` leads to /<lang>/; on the landing page the section is right there.
        nav += f'<a href="{pre}#benchmarks">{n["bench"]}</a>'
    name = next(nm for c, nm, _, _ in LANGS if c == lang)
    globe = icon('<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18"/>', 15)
    box = f'<input id="q" type="search" placeholder="{search}" autocomplete="off">' if search else ""
    github = f'<a class="btn github" href="https://github.com/{REPO}">GitHub</a>' if REPO else ""
    install = f'<a class="btn install-link" href="{pre}install/">{n["install"]}</a>'
    burger = icon('<path d="M4 7h16M4 12h16M4 17h16"/>', 20)
    return (f'<header><div class="bar"><button class="burger" aria-label="Menu" aria-expanded="false">{burger}</button>'
            f'<a class="brand" href="{pre or "./"}">{LOGO} Elfo</a><nav class="top">{nav}</nav>'
            f'<div class="right">{box}<details class="lang"><summary class="btn">{globe}<span>{name}</span></summary>'
            f'<div>{lang_links(lang, path)}</div></details>{github}'
            f'{install}<span class="ver">v{version()}</span></div></div></header>'
            f'<div class="scrim"></div><nav class="drawer"><div class="drawer-top">{nav}'
            f'<a href="{pre}install/">{n["install"]}</a></div>{side}</nav>')


def lang_links(current, path):
    return "".join(f'<a href="{path(c)}" lang="{c}"{" class=on" if c == current else ""}>{html.escape(n)}</a>'
                   for c, n, _, _ in LANGS)


def icon(paths, size):
    return (f'<svg viewBox="0 0 24 24" width="{size}" height="{size}" fill="none" stroke="currentColor" '
            f'stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{paths}</svg>')


GEAR = ('<circle cx="12" cy="12" r="3.2"/><path d="M12 3v3M12 18v3M3 12h3M18 12h3M5.6 5.6l2.1 2.1M16.3 16.3l2.1 2.1'
        'M5.6 18.4l2.1-2.1M16.3 7.7l2.1-2.1"/><circle cx="12" cy="12" r="6.4"/>')


def heading(eyebrow, title, sub=""):
    lead = f'<p class="sub">{sub}</p>' if sub else ""
    return f'<span class="eyebrow">{eyebrow}</span><h2>{title}</h2>{lead}'


def apps_section(lang, more):
    """Only software that was actually run and answered (data.py)."""
    if not APPS:
        return ""
    items = "".join(
        f'<div class="app"><h3>{a["name"]} <span class="tag">{a["tag"]}</span></h3>'
        f'<p>{a["text"][lang]}</p><code>{html.escape(a["command"])}</code></div>' for a in APPS)
    return (f'<section class="section tint" id="run"><div class="bar">{heading(*more["run"])}'
            f'<div class="grid">{items}</div></div></section>')


GUI_ANCHOR = {"en": "graphical-programs", "pt": "programas-gráficos", "es": "programas-gráficos",
              "zh": "图形程序"}


def desktop_section(lang, more):
    """Graphical programs, with a real screenshot of a desktop running in a container."""
    eyebrow, title, sub, alt, link = more["desktop"]
    commands = "elfo build -t my-desktop .\nelfo run --gui my-desktop"
    return (f'<section class="section" id="desktop"><div class="bar">{heading(eyebrow, title, sub)}'
            f'<img class="screen" src="../assets/xfce.jpg" alt="{alt}" loading="lazy" width="1920" height="804">'
            f'<div class="under"><pre><code>{commands}</code></pre>'
            f'<a class="btn big" href="containers/#{GUI_ANCHOR[lang]}">{link} &rarr;</a></div></div></section>')


def bench_section(lang, more):
    """Times measured on one PC (data.py); in every chart a shorter bar is better."""
    if not BENCHES:
        return ""
    # Portuguese and Spanish write decimals with a comma.
    local = (lambda t: t.replace(".", ",")) if lang in ("pt", "es") else str
    charts = []
    for bench in BENCHES:
        title, sub = bench["text"][lang]
        worst = max(value for _, value, _ in bench["rows"])
        rows = "".join(
            f'<div class="row{" us" if label.startswith("Elfo") else ""}"><span>{label}</span>'
            f'<span class="track"><i style="width:{100 * value / worst:.1f}%"></i></span><em>{local(shown)}</em></div>'
            for label, value, shown in bench["rows"])
        charts.append(f'<div class="bench"><h3>{title}</h3><p>{sub}</p>{rows}</div>')
    return (f'<section class="section" id="benchmarks"><div class="bar">{heading(*more["speed"])}'
            f'<div class="benches">{"".join(charts)}</div><p class="method">{METHOD[lang]}</p></div></section>')


def landing(lang):
    t = HOME[lang]
    more = MORE[lang]
    command = f"cargo install --git https://github.com/{REPO}" if REPO else "cargo build --release"
    cards = "".join(
        f'<div class="card">{icon(paths, 34)}<h3>{title}</h3><p>{text}</p></div>'
        for paths, (title, text) in zip(ICONS, t["cards"]))
    facts = "".join(f"<span>{f}</span>" for f in t["facts"])
    copy_icon = icon('<rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V5a1 1 0 0 1 1-1h9"/>', 15)
    eyebrow, title, steps = more["start"]
    steps = "".join(
        f'<div class="card"><h3>{name}</h3><p>{text}</p><pre><code>{html.escape(code)}</code></pre></div>'
        for (name, text), code in zip(steps, [command, "elfo pull redis:7-alpine", "elfo compose up"]))
    d_eyebrow, d_title, d_sub, d_link = more["docker"]
    checks = "".join(f"<li>{c}</li>" for c in DOCKER)
    cta_title, cta_sub = more["cta"]
    links = "".join(f'<a href="{slug}/">{NAV[lang][key]}</a>' for slug, key in
                    [("overview", "docs"), ("how-it-works", "arch"), ("compatibility", "compat")])
    return f"""<!doctype html>
<html lang="{lang}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Elfo · {t["title"]}</title><meta name="description" content="{html.escape(t["lead"])}">
{FONTS}<link rel="stylesheet" href="../style.css"></head>
<body class="home">
{header(lang, "", path=lambda c: f"../{c}/")}
<section class="hero"><div class="bar">
<div><span class="badge">{icon(GEAR, 15)} <b>[ Rust ]</b> {t["badge"]}</span>
<h1>{t["h1"]}</h1>
<p class="lead">{t["lead"]}</p>
<div class="actions"><button class="install" data-copy="{command}" title="{t["copy"]}">{t["cargo"]} <code>{command}</code> {copy_icon}</button>
<a class="btn big" href="overview/">{t["read"]} &rarr;</a></div></div>
<div class="term"><div class="tab"><span class="name">&gt;_ Windows Terminal <i>&#10005;</i></span><span class="plus">+&#8964;</span><span class="win"><span>&#8212;</span><span>&#9633;</span><span>&#10005;</span></span></div><pre>{TERMINAL}</pre></div>
</div></section>
<section class="cards"><div class="bar">{cards}</div></section>
<div class="strip"><div class="facts">{facts}</div></div>
{desktop_section(lang, more)}
{apps_section(lang, more)}
{bench_section(lang, more)}
<section class="section tint"><div class="bar">{heading(eyebrow, title)}<div class="steps">{steps}</div></div></section>
<section class="section"><div class="bar split"><div>{heading(d_eyebrow, d_title, d_sub)}<a class="btn big" href="compatibility/">{d_link} &rarr;</a></div>
<ul class="checks">{checks}</ul></div></section>
<section class="section tint cta"><div class="bar"><h2>{cta_title}</h2><p class="sub">{cta_sub}</p>
<div class="actions"><a class="btn big" href="install/">{NAV[lang]["install"]}</a><a class="btn big" href="overview/">{t["read"]} &rarr;</a></div></div></section>
<footer class="foot"><div class="bar"><span>{more["foot"]}</span><span>{links}<span class="ver">v{version()}</span></span></div></footer>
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
    shutil.copytree(ROOT / "assets", OUT / "assets")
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
            side = sidebar(code, plist, p)
            prev = plist[i - 1] if i else None
            nxt = plist[i + 1] if i + 1 < len(plist) else None
            nav = '<div class="pn">'
            nav += f'<a class="p" href="../{prev["slug"]}/">&larr; {ui["prev"]}<br><b>{html.escape(prev["title"])}</b></a>' if prev else "<span></span>"
            nav += f'<a class="n" href="../{nxt["slug"]}/">{ui["next"]} &rarr;<br><b>{html.escape(nxt["title"])}</b></a>' if nxt else "<span></span>"
            nav += "</div>"
            page = f"""<!doctype html>
<html lang="{code}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{html.escape(p["title"])} · Elfo</title>
{FONTS}<link rel="stylesheet" href="../../style.css"></head>
<body>
{header(code, "../", search, lambda c: f'../../{c}/{p["slug"]}/', side)}
<div class="wrap"><nav class="side">{side}</nav>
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
