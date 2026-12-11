"""Baixa o PHP 8.3 do Alpine v3.21 (x86_64) e o fecho de dependências dele para fixtures/alpine-php.

Lê os índices APKINDEX de main e community, resolve as dependências (nomes de pacote e sonames
`so:`) a partir de `php83` e extrai cada .apk. Os links simbólicos viram cópias, porque o tar do
Windows não os cria sem privilégio; por isso usamos posixpath (os.path usa \\ no Windows).
Os binários não vão para o git (ver .gitignore).
"""

import io
import os
import posixpath
import re
import tarfile
import urllib.request

RAIZ = "https://dl-cdn.alpinelinux.org/alpine/v3.21"
REPOS = ["main", "community"]
ALVO = "php83"
DESTINO = os.path.dirname(os.path.abspath(__file__))


def indice(repo):
    """Pacotes de um repositório: nome -> (repo, campos do APKINDEX)."""
    with urllib.request.urlopen(f"{RAIZ}/{repo}/x86_64/APKINDEX.tar.gz") as r:
        dados = r.read()
    with tarfile.open(fileobj=io.BytesIO(dados), mode="r:gz") as tf:
        texto = tf.extractfile("APKINDEX").read().decode("utf-8")
    pacotes = {}
    for bloco in texto.strip().split("\n\n"):
        campos = {}
        for linha in bloco.split("\n"):
            if len(linha) > 2 and linha[1] == ":":
                campos.setdefault(linha[0], []).append(linha[2:])
        if "P" in campos:
            pacotes[campos["P"][0]] = (repo, campos)
    return pacotes


def base(req):
    return re.split(r"[<>=~]", req)[0].strip()


def fecho(alvo, pacotes):
    """Conjunto de pacotes necessários para `alvo`, seguindo dependências e provedores."""
    provedor = {}
    for nome, (_, campos) in pacotes.items():
        provedor.setdefault(nome, nome)
        for p in campos.get("p", []):
            for token in p.split():
                provedor.setdefault(base(token), nome)
    visto, pilha = set(), [alvo]
    while pilha:
        nome = pilha.pop()
        if nome in visto:
            continue
        visto.add(nome)
        _, campos = pacotes[nome]
        for linha in campos.get("D", [""]):
            for req in linha.split():
                if req.startswith("!"):
                    continue
                dono = provedor.get(base(req))
                if dono is None:
                    print("aviso: sem provedor para", req)
                    continue
                pilha.append(dono)
    return sorted(visto)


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
                origem = m.linkname if m.islnk() else posixpath.normpath(
                    posixpath.join(posixpath.dirname(m.name), m.linkname)
                )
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
    pacotes = {}
    for repo in REPOS:
        pacotes.update(indice(repo))
    nomes = fecho(ALVO, pacotes)
    print(len(nomes), "pacotes:", " ".join(nomes))
    for nome in nomes:
        repo, campos = pacotes[nome]
        arq = f"{nome}-{campos['V'][0]}.apk"
        print("baixando", repo, arq)
        with urllib.request.urlopen(f"{RAIZ}/{repo}/x86_64/{arq}") as r:
            extrair(r.read(), DESTINO)
    print("pronto:", DESTINO)


if __name__ == "__main__":
    main()
