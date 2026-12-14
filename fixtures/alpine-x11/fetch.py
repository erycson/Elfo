"""Downloads X11 programs from Alpine v3.21 (x86_64) and their dependency closure into
fixtures/alpine-x11/root, the root of an image for `run --gui`.

`python fetch.py [package ...]` (default: xterm xeyes xclock font-dejavu). Symbolic links become
copies, because Windows cannot create them without privilege. Nothing here but this script is
committed to git (see .gitignore).
"""

import io
import os
import posixpath
import re
import sys
import tarfile
import urllib.request

ROOT_URL = "https://dl-cdn.alpinelinux.org/alpine/v3.21"
REPOS = ["main", "community"]
TARGETS = sys.argv[1:] or ["xterm", "xeyes", "xclock", "font-dejavu"]
DEST = os.path.join(os.path.dirname(os.path.abspath(__file__)), "root")


def index(repo):
    """Packages of a repository: name -> (repo, APKINDEX fields)."""
    with urllib.request.urlopen(f"{ROOT_URL}/{repo}/x86_64/APKINDEX.tar.gz") as r:
        data = r.read()
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tf:
        text = tf.extractfile("APKINDEX").read().decode("utf-8")
    packages = {}
    for block in text.strip().split("\n\n"):
        fields = {}
        for line in block.split("\n"):
            if len(line) > 2 and line[1] == ":":
                fields.setdefault(line[0], []).append(line[2:])
        if "P" in fields:
            packages[fields["P"][0]] = (repo, fields)
    return packages


def base(req):
    return re.split(r"[<>=~]", req)[0].strip()


def closure(targets, packages):
    """Set of packages needed for `targets`, following dependencies and providers."""
    provider = {}
    for name, (_, fields) in packages.items():
        provider.setdefault(name, name)
        for p in fields.get("p", []):
            for token in p.split():
                provider.setdefault(base(token), name)
    seen, stack = set(), list(targets)
    while stack:
        name = stack.pop()
        if name in seen:
            continue
        seen.add(name)
        _, fields = packages[name]
        for line in fields.get("D", [""]):
            for req in line.split():
                if req.startswith("!"):
                    continue
                owner = provider.get(base(req))
                if owner is None:
                    print("warning: no provider for", req)
                    continue
                stack.append(owner)
    return sorted(seen)


def extract(data, dest):
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tf:
        members = tf.getmembers()
        by_name = {m.name: m for m in members}
        for m in members:
            if m.name.startswith("."):
                continue  # apk metadata (.PKGINFO, .SIGN...)
            target = os.path.abspath(os.path.join(dest, m.name))
            if not target.startswith(dest + os.sep):
                raise SystemExit(f"path outside {dest}: {m.name}")
            if m.isdir():
                os.makedirs(target, exist_ok=True)
                continue
            os.makedirs(os.path.dirname(target), exist_ok=True)
            # A link may point to another link.
            source = m
            for _ in range(16):
                if source is None or not (source.issym() or source.islnk()):
                    break
                source = by_name.get(source.linkname if source.islnk() else posixpath.normpath(
                    posixpath.join(posixpath.dirname(source.name), source.linkname)))
            if source is None or not source.isfile():
                continue
            content = tf.extractfile(source).read()
            with open(target, "wb") as out:
                out.write(content)
            os.chmod(target, 0o755 if (m.mode & 0o111) else 0o644)


def main():
    packages = {}
    for repo in REPOS:
        packages.update(index(repo))
    names = closure(TARGETS, packages)
    print(len(names), "packages:", " ".join(names))
    for name in names:
        repo, fields = packages[name]
        apkfile = f"{name}-{fields['V'][0]}.apk"
        print("downloading", repo, apkfile)
        with urllib.request.urlopen(f"{ROOT_URL}/{repo}/x86_64/{apkfile}") as r:
            extract(r.read(), DEST)
    print("done:", DEST)


if __name__ == "__main__":
    main()
