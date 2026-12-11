"""Baixa python3 3.12.16 e as bibliotecas que ele exige do Alpine v3.21 (x86_64) para fixtures/alpine-py.

Os pacotes usam links simbólicos; o tar do Windows não os cria sem privilégio, então cada link
é materializado como cópia do alvo. Os binários não vão para o git (ver .gitignore).
"""
import io
import os
import posixpath
import tarfile
import urllib.request

BASE = "https://dl-cdn.alpinelinux.org/alpine/v3.21/main/x86_64"
PACOTES = [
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
DESTINO = os.path.dirname(os.path.abspath(__file__))


def extrair(dados, destino):
    with tarfile.open(fileobj=io.BytesIO(dados), mode="r:gz") as tf:
        membros = tf.getmembers()
        por_nome = {m.name: m for m in membros}
        for m in membros:
            if m.name.startswith("."):
                continue  # metadados do apk (.PKGINFO, .SIGN...)
            alvo = os.path.join(destino, m.name)
            if m.isdir():
                os.makedirs(alvo, exist_ok=True)
                continue
            os.makedirs(os.path.dirname(alvo), exist_ok=True)
            if m.issym() or m.islnk():
                origem = posixpath.normpath(posixpath.join(posixpath.dirname(m.name), m.linkname))
                if m.islnk():
                    origem = m.linkname
                fonte = por_nome.get(origem)
                if fonte is None or not fonte.isfile():
                    continue
                conteudo = tf.extractfile(fonte).read()
            elif m.isfile():
                conteudo = tf.extractfile(m).read()
            else:
                continue
            with open(alvo, "wb") as out:
                out.write(conteudo)
            os.chmod(alvo, 0o755 if (m.mode & 0o111) else 0o644)


def main():
    for pkg in PACOTES:
        print("baixando", pkg)
        with urllib.request.urlopen(f"{BASE}/{pkg}") as r:
            extrair(r.read(), DESTINO)
    print("pronto:", DESTINO)


if __name__ == "__main__":
    main()
