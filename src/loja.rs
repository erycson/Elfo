//! Loja local de imagens e volumes nomeados, em `ELFO_HOME` (padrão `%USERPROFILE%\.elfo`).
//! Uma imagem é o tar OCI/`docker save` guardado sob cada um dos seus nomes (`nome:etiqueta`).

use std::fs;
use std::path::{Path, PathBuf};

pub fn casa() -> PathBuf {
    if let Some(h) = std::env::var_os("ELFO_HOME") {
        return PathBuf::from(h);
    }
    let base = std::env::var_os("USERPROFILE").unwrap_or_else(|| ".".into());
    PathBuf::from(base).join(".elfo")
}

/// `nome` sem etiqueta vira `nome:latest`.
pub fn nome_completo(nome: &str) -> String {
    let ultimo = nome.rsplit('/').next().unwrap_or(nome);
    if ultimo.contains(':') || nome.contains('@') {
        nome.to_string()
    } else {
        format!("{nome}:latest")
    }
}

fn arquivo_seguro(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '+'
            }
        })
        .collect()
}

pub fn caminho_da_imagem(nome: &str) -> PathBuf {
    casa()
        .join("images")
        .join(format!("{}.tar", arquivo_seguro(&nome_completo(nome))))
}

/// A imagem guardada sob esse nome, se existir.
pub fn acha_imagem(nome: &str) -> Option<PathBuf> {
    Some(caminho_da_imagem(nome)).filter(|p| p.is_file())
}

/// Guarda os bytes de um tar de imagem sob um nome.
pub fn guarda(nome: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let p = caminho_da_imagem(nome);
    fs::create_dir_all(p.parent().expect("pasta pai"))
        .map_err(|e| format!("{}: {e}", p.display()))?;
    fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
    fs::write(p.with_extension("nome"), nome_completo(nome)).map_err(|e| e.to_string())?;
    Ok(p)
}

/// Nomes que o próprio tar traz: `RepoTags` do `docker save` e a anotação `ref.name` do OCI.
pub fn nomes_do_tar(bytes: &[u8]) -> Result<Vec<String>, String> {
    let itens = crate::tar::le(bytes).map_err(|e| format!("nao e uma imagem ({e})"))?;
    let mut nomes = Vec::new();
    for i in &itens {
        let c = i.caminho.trim_start_matches("./");
        if c == "manifest.json"
            && let Ok(j) = serde_json::from_slice::<serde_json::Value>(&i.dados)
        {
            for m in j.as_array().into_iter().flatten() {
                for t in m["RepoTags"].as_array().into_iter().flatten() {
                    nomes.extend(t.as_str().map(str::to_string));
                }
            }
        }
        if c == "index.json"
            && let Ok(j) = serde_json::from_slice::<serde_json::Value>(&i.dados)
        {
            for m in j["manifests"].as_array().into_iter().flatten() {
                if let Some(n) = m["annotations"]["org.opencontainers.image.ref.name"].as_str() {
                    nomes.push(n.to_string());
                }
            }
        }
    }
    Ok(nomes)
}

/// `load <tar> [-t nome]`: copia a imagem para a loja. Devolve os nomes gravados.
pub fn carrega(tar: &Path, nome: Option<&str>) -> Result<Vec<String>, String> {
    let bytes = fs::read(tar).map_err(|e| format!("{}: {e}", tar.display()))?;
    // Confere que é mesmo uma imagem antes de guardar.
    crate::imagem::le_bytes(&bytes)?;
    let mut nomes = match nome {
        Some(n) => vec![n.to_string()],
        None => nomes_do_tar(&bytes)?,
    };
    if nomes.is_empty() {
        return Err("a imagem nao traz nome: use load <tar> -t nome[:etiqueta]".to_string());
    }
    nomes.iter_mut().for_each(|n| *n = nome_completo(n));
    for n in &nomes {
        guarda(n, &bytes)?;
    }
    Ok(nomes)
}

/// Nomes das imagens na loja.
pub fn lista() -> Result<Vec<String>, String> {
    let mut v = Vec::new();
    let Ok(rd) = fs::read_dir(casa().join("images")) else {
        return Ok(v);
    };
    for e in rd.filter_map(Result::ok) {
        if e.path().extension().is_some_and(|x| x == "nome")
            && let Ok(n) = fs::read_to_string(e.path())
        {
            v.push(n);
        }
    }
    v.sort();
    Ok(v)
}

/// Pasta de um volume nomeado (criada na primeira vez).
pub fn volume(nome: &str) -> Result<PathBuf, String> {
    if nome.is_empty() || nome.contains(['/', '\\', ':']) || nome.starts_with('.') {
        return Err(format!("nome de volume invalido: {nome}"));
    }
    let p = casa().join("volumes").join(nome);
    // O filho do AppContainer só recalcula o caminho: quem cria a pasta é o pai.
    if !crate::sandbox::eh_filho() {
        fs::create_dir_all(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(p)
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn nomes_ganham_latest() {
        assert_eq!(nome_completo("app"), "app:latest");
        assert_eq!(nome_completo("app:2"), "app:2");
        assert_eq!(
            nome_completo("localhost:5000/app"),
            "localhost:5000/app:latest"
        );
        assert_eq!(nome_completo("a/b@sha256:ff"), "a/b@sha256:ff");
    }

    #[test]
    fn volume_recusa_caminho() {
        assert!(volume("../x").is_err());
        assert!(volume("").is_err());
    }
}
