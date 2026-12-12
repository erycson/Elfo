"""Downloads PHP 8.3 from Alpine v3.21 (x86_64) and its dependency closure into fixtures/alpine-php.

Reads the APKINDEX indexes of main and community, resolves the dependencies (package names and sonames
`so:`) starting from `php83`, and extracts each .apk. Symbolic links become copies, because Windows
tar cannot create them without privilege; that is why we use posixpath (os.path uses \\ on Windows).
The binaries are not committed to git (see .gitignore).
"""

import io
import os
import posixpath
import re
import tarfile
import urllib.request

ROOT_URL = "https://dl-cdn.alpinelinux.org/alpine/v3.21"
REPOS = ["main", "community"]
TARGET = "php83"
DEST = os.path.dirname(os.path.abspath(__file__))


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


def closure(target, packages):
    """Set of packages needed for `target`, following dependencies and providers."""
    provider = {}
    for name, (_, fields) in packages.items():
        provider.setdefault(name, name)
        for p in fields.get("p", []):
            for token in p.split():
                provider.setdefault(base(token), name)
    seen, stack = set(), [target]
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
            target = os.path.join(dest, m.name)
            if m.isdir():
                os.makedirs(target, exist_ok=True)
                continue
            os.makedirs(os.path.dirname(target), exist_ok=True)
            if m.issym() or m.islnk():
                source = m.linkname if m.islnk() else posixpath.normpath(
                    posixpath.join(posixpath.dirname(m.name), m.linkname)
                )
                src_member = by_name.get(source)
                if src_member is None or not src_member.isfile():
                    continue
                content = tf.extractfile(src_member).read()
            elif m.isfile():
                content = tf.extractfile(m).read()
            else:
                continue
            with open(target, "wb") as out:
                out.write(content)
            os.chmod(target, 0o755 if (m.mode & 0o111) else 0o644)


def main():
    packages = {}
    for repo in REPOS:
        packages.update(index(repo))
    names = closure(TARGET, packages)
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
