"""Downloads python3 3.12.16 and the libraries it needs from Alpine v3.21 (x86_64) into fixtures/alpine-py.

The packages use symbolic links; Windows tar cannot create them without privilege, so each link
is materialized as a copy of its target. The binaries are not committed to git (see .gitignore).
"""
import io
import os
import posixpath
import tarfile
import urllib.request

BASE = "https://dl-cdn.alpinelinux.org/alpine/v3.21/main/x86_64"
PACKAGES = [
    "musl-1.2.5-r12.apk",
    "python3-3.12.16-r0.apk",
    "libssl3-3.3.7-r2.apk",
    "libcrypto3-3.3.7-r2.apk",
    "libexpat-2.11.0-r0.apk",
    "libbz2-1.0.8-r6.apk",
    "libffi-3.8.2-r0.apk",
    "gdbm-1.24-r0.apk",
    "xz-libs-5.8.5-r0.apk",
    "mpdecimal-4.0.0-r0.apk",
    "ncurses-libs-6.5_p20241006-r3.apk",
    "libncursesw-6.5_p20241006-r3.apk",
    "libpanelw-6.5_p20241006-r3.apk",
    "readline-8.2.13-r0.apk",
    "sqlite-libs-3.48.0-r4.apk",
    "zlib-1.4-r0.apk",
    "libuuid-2.40.4-r1.apk",
]
DEST = os.path.dirname(os.path.abspath(__file__))


def extrair(data, dest):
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
                source = posixpath.normpath(posixpath.join(posixpath.dirname(m.name), m.linkname))
                if m.islnk():
                    source = m.linkname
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
    for pkg in PACKAGES:
        print("downloading", pkg)
        with urllib.request.urlopen(f"{BASE}/{pkg}") as r:
            extrair(r.read(), DEST)
    print("done:", DEST)


if __name__ == "__main__":
    main()
