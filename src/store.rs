//! Loja local de imagens e volumes nomeados, em `ELFO_HOME` (padrão `%USERPROFILE%\.elfo`).
//! Uma imagem é o tar OCI/`docker save` guardado sob cada um dos seus nomes (`name:tag`).

use std::fs;
use std::path::{Path, PathBuf};

pub fn home() -> PathBuf {
    if let Some(h) = std::env::var_os("ELFO_HOME") {
        return PathBuf::from(h);
    }
    let base = std::env::var_os("USERPROFILE").unwrap_or_else(|| ".".into());
    PathBuf::from(base).join(".elfo")
}

/// `name` sem etiqueta vira `name:latest`.
pub fn name_full(name: &str) -> String {
    let last = name.rsplit('/').next().unwrap_or(name);
    if last.contains(':') || name.contains('@') {
        name.to_string()
    } else {
        format!("{name}:latest")
    }
}

fn file_safe(s: &str) -> String {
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

pub fn image_path(name: &str) -> PathBuf {
    home()
        .join("images")
        .join(format!("{}.tar", file_safe(&name_full(name))))
}

/// A imagem guardada sob esse nome, se existir.
pub fn find_image(name: &str) -> Option<PathBuf> {
    Some(image_path(name)).filter(|p| p.is_file())
}

/// Guarda os bytes de um tar de imagem sob um nome.
pub fn keep(name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let p = image_path(name);
    fs::create_dir_all(p.parent().expect("pasta pai"))
        .map_err(|e| format!("{}: {e}", p.display()))?;
    fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
    fs::write(p.with_extension("nome"), name_full(name)).map_err(|e| e.to_string())?;
    Ok(p)
}

/// Nomes que o próprio tar traz: `RepoTags` do `docker save` e a anotação `ref.name` do OCI.
pub fn tar_names(bytes: &[u8]) -> Result<Vec<String>, String> {
    let items = crate::tar::read(bytes).map_err(|e| format!("nao e uma imagem ({e})"))?;
    let mut names = Vec::new();
    for i in &items {
        let c = i.path.trim_start_matches("./");
        if c == "manifest.json"
            && let Ok(j) = serde_json::from_slice::<serde_json::Value>(&i.data)
        {
            for m in j.as_array().into_iter().flatten() {
                for t in m["RepoTags"].as_array().into_iter().flatten() {
                    names.extend(t.as_str().map(str::to_string));
                }
            }
        }
        if c == "index.json"
            && let Ok(j) = serde_json::from_slice::<serde_json::Value>(&i.data)
        {
            for m in j["manifests"].as_array().into_iter().flatten() {
                if let Some(n) = m["annotations"]["org.opencontainers.image.ref.name"].as_str() {
                    names.push(n.to_string());
                }
            }
        }
    }
    Ok(names)
}

/// `load <tar> [-t name]`: copia a imagem para a loja. Devolve os nomes gravados.
pub fn load(tar: &Path, name: Option<&str>) -> Result<Vec<String>, String> {
    let bytes = fs::read(tar).map_err(|e| format!("{}: {e}", tar.display()))?;
    // Confere que é mesmo uma imagem antes de guardar.
    crate::image::read_bytes(&bytes)?;
    let mut names = match name {
        Some(n) => vec![n.to_string()],
        None => tar_names(&bytes)?,
    };
    if names.is_empty() {
        return Err("a imagem nao traz nome: use load <tar> -t nome[:etiqueta]".to_string());
    }
    names.iter_mut().for_each(|n| *n = name_full(n));
    for n in &names {
        keep(n, &bytes)?;
    }
    Ok(names)
}

/// Nomes das imagens na loja.
pub fn list() -> Result<Vec<String>, String> {
    let mut v = Vec::new();
    let Ok(rd) = fs::read_dir(home().join("images")) else {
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
pub fn volume(name: &str) -> Result<PathBuf, String> {
    if name.is_empty() || name.contains(['/', '\\', ':']) || name.starts_with('.') {
        return Err(format!("nome de volume invalido: {name}"));
    }
    let p = home().join("volumes").join(name);
    // O filho do AppContainer só recalcula o caminho: quem cria a pasta é o pai.
    if !crate::sandbox::is_child() {
        fs::create_dir_all(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_get_latest() {
        assert_eq!(name_full("app"), "app:latest");
        assert_eq!(name_full("app:2"), "app:2");
        assert_eq!(name_full("localhost:5000/app"), "localhost:5000/app:latest");
        assert_eq!(name_full("a/b@sha256:ff"), "a/b@sha256:ff");
    }

    #[test]
    fn volume_rejects_path() {
        assert!(volume("../x").is_err());
        assert!(volume("").is_err());
    }
}
