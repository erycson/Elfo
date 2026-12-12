//! `pull`: baixa uma imagem de um registro (API v2 do Docker/OCI) pelo WinHTTP do Windows, que
//! já cuida de TLS, proxy e redirecionamentos. O resultado é um tar OCI na loja local.

use crate::json::aspas;
use crate::{loja, sha256, tar};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Networking::WinHttp::*;

const TIPOS: &str = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

fn largo(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

struct Resposta {
    status: u32,
    cabecalhos: String,
    corpo: Vec<u8>,
}

struct Handle(*mut core::ffi::c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle aberto por WinHttp*.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

/// GET em `https://host/caminho` (ou `http` para `localhost`), com cabeçalhos extras.
fn obtem(url: &str, extras: &[String]) -> Result<Resposta, String> {
    let (https, resto) = match url.strip_prefix("https://") {
        Some(r) => (true, r),
        None => (false, url.strip_prefix("http://").ok_or("url sem esquema")?),
    };
    let (autoridade, caminho) = resto
        .split_once('/')
        .map_or((resto, "/".to_string()), |(a, c)| (a, format!("/{c}")));
    let (host, porta) = match autoridade.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| "porta invalida")?),
        None => (autoridade, if https { 443 } else { 80 }),
    };
    // SAFETY: cadeias UTF-16 terminadas em NUL vivem durante as chamadas; os handles fecham no Drop.
    unsafe {
        let sessao = Handle(WinHttpOpen(
            largo("elfo").as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ));
        if sessao.0.is_null() {
            return Err("WinHttpOpen falhou".into());
        }
        let con = Handle(WinHttpConnect(sessao.0, largo(host).as_ptr(), porta, 0));
        if con.0.is_null() {
            return Err(format!("nao conectou em {host}"));
        }
        let req = Handle(WinHttpOpenRequest(
            con.0,
            largo("GET").as_ptr(),
            largo(&caminho).as_ptr(),
            null(),
            null(),
            null(),
            if https { WINHTTP_FLAG_SECURE } else { 0 },
        ));
        if req.0.is_null() {
            return Err("WinHttpOpenRequest falhou".into());
        }
        for h in extras {
            let w = largo(h);
            WinHttpAddRequestHeaders(
                req.0,
                w.as_ptr(),
                u32::MAX,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            );
        }
        if WinHttpSendRequest(req.0, null(), 0, null(), 0, 0, 0) == 0
            || WinHttpReceiveResponse(req.0, null_mut()) == 0
        {
            return Err(format!(
                "{url}: a requisicao falhou (erro {})",
                windows_sys::Win32::Foundation::GetLastError()
            ));
        }
        let mut status = 0u32;
        let mut n = 4u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut n,
            null_mut(),
        );
        let mut n = 0u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            null(),
            null_mut(),
            &mut n,
            null_mut(),
        );
        let mut buf = vec![0u16; (n as usize / 2) + 1];
        let mut n = (buf.len() * 2) as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            null(),
            buf.as_mut_ptr().cast(),
            &mut n,
            null_mut(),
        );
        let cabecalhos = String::from_utf16_lossy(&buf[..(n as usize / 2).min(buf.len())]);
        let mut corpo = Vec::new();
        let mut bloco = vec![0u8; 1 << 20];
        loop {
            let mut lido = 0u32;
            if WinHttpReadData(
                req.0,
                bloco.as_mut_ptr().cast(),
                bloco.len() as u32,
                &mut lido,
            ) == 0
            {
                return Err(format!("{url}: leitura interrompida"));
            }
            if lido == 0 {
                break;
            }
            corpo.extend_from_slice(&bloco[..lido as usize]);
        }
        Ok(Resposta {
            status,
            cabecalhos,
            corpo,
        })
    }
}

fn cabecalho<'a>(r: &'a Resposta, nome: &str) -> Option<&'a str> {
    r.cabecalhos.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(nome).then(|| v.trim())
    })
}

/// `registro/repositorio:etiqueta` (ou `@digest`), com os padrões do Docker Hub.
#[derive(Debug, PartialEq)]
pub struct Referencia {
    pub registro: String,
    pub repo: String,
    pub etiqueta: String,
}

pub fn referencia(s: &str) -> Result<Referencia, String> {
    let (corpo, etiqueta) = if let Some((c, d)) = s.split_once('@') {
        (c, d.to_string())
    } else {
        let ultimo = s.rsplit('/').next().unwrap_or(s);
        match ultimo.rsplit_once(':') {
            Some((_, t)) => (&s[..s.len() - t.len() - 1], t.to_string()),
            None => (s, "latest".to_string()),
        }
    };
    let (primeiro, resto) = corpo.split_once('/').unwrap_or(("", corpo));
    let eh_registro =
        !resto.is_empty() && (primeiro.contains(['.', ':']) || primeiro == "localhost");
    let (registro, repo) = if eh_registro {
        (primeiro.to_string(), resto.to_string())
    } else if corpo.contains('/') {
        ("registry-1.docker.io".to_string(), corpo.to_string())
    } else {
        (
            "registry-1.docker.io".to_string(),
            format!("library/{corpo}"),
        )
    };
    if repo.is_empty() {
        return Err(format!("referencia invalida: {s}"));
    }
    Ok(Referencia {
        registro,
        repo,
        etiqueta,
    })
}

struct Cliente {
    base: String,
    repo: String,
    token: Option<String>,
}

impl Cliente {
    fn get(&mut self, caminho: &str, aceita: &str) -> Result<Resposta, String> {
        let url = format!("{}/v2/{}/{caminho}", self.base, self.repo);
        let mut h = vec![format!("Accept: {aceita}")];
        if let Some(t) = &self.token {
            h.push(format!("Authorization: Bearer {t}"));
        }
        let r = obtem(&url, &h)?;
        if r.status == 401 && self.token.is_none() {
            let desafio =
                cabecalho(&r, "www-authenticate").ok_or("401 sem desafio de autenticacao")?;
            self.token = Some(self.busca_token(desafio)?);
            return self.get(caminho, aceita);
        }
        if r.status != 200 {
            let corpo = String::from_utf8_lossy(&r.corpo)
                .chars()
                .take(200)
                .collect::<String>();
            return Err(format!("{url}: HTTP {} {corpo}", r.status));
        }
        Ok(r)
    }

    fn busca_token(&self, desafio: &str) -> Result<String, String> {
        let campo = |n: &str| {
            let p = desafio.find(&format!("{n}=\""))? + n.len() + 2;
            Some(desafio[p..].split('"').next()?.to_string())
        };
        let reino = campo("realm").ok_or("desafio sem realm")?;
        let mut url = format!("{reino}?scope=repository:{}:pull", self.repo);
        if let Some(s) = campo("service") {
            url.push_str(&format!("&service={s}"));
        }
        let r = obtem(&url, &[])?;
        if r.status != 200 {
            return Err(format!("token: HTTP {}", r.status));
        }
        let j: serde_json::Value = serde_json::from_slice(&r.corpo).map_err(|e| e.to_string())?;
        j["token"]
            .as_str()
            .or(j["access_token"].as_str())
            .map(str::to_string)
            .ok_or_else(|| "resposta de token sem token".to_string())
    }
}

/// Baixa `nome` e o guarda na loja. Devolve o nome completo gravado.
pub fn pull(nome: &str) -> Result<String, String> {
    let r = referencia(nome)?;
    let https = !(r.registro.starts_with("localhost") || r.registro.starts_with("127.0.0.1"));
    let mut c = Cliente {
        base: format!("{}://{}", if https { "https" } else { "http" }, r.registro),
        repo: r.repo.clone(),
        token: None,
    };
    let mut resp = c.get(&format!("manifests/{}", r.etiqueta), TIPOS)?;
    let (mut m, mut bruto) = (json(&resp.corpo)?, resp.corpo.clone());
    // Índice (multi-arquitetura): desce até o manifesto linux/amd64.
    if let Some(lista) = m["manifests"].as_array() {
        let escolhido = lista
            .iter()
            .find(|x| x["platform"]["os"] == "linux" && x["platform"]["architecture"] == "amd64")
            .ok_or("a imagem nao tem versao linux/amd64")?;
        let dig = escolhido["digest"]
            .as_str()
            .ok_or("manifesto sem digest")?
            .to_string();
        resp = c.get(&format!("manifests/{dig}"), TIPOS)?;
        bruto = resp.corpo.clone();
        m = json(&bruto)?;
    }
    let baixa = |c: &mut Cliente, dig: &str| -> Result<Vec<u8>, String> {
        let b = c.get(&format!("blobs/{dig}"), "*/*")?.corpo;
        let esperado = dig
            .strip_prefix("sha256:")
            .ok_or("digest que nao e sha256")?;
        if sha256::hex(&b) != esperado {
            return Err(format!("o blob {dig} chegou corrompido"));
        }
        Ok(b)
    };
    let cfg_dig = m["config"]["digest"]
        .as_str()
        .ok_or("manifesto sem config")?
        .to_string();
    let config = baixa(&mut c, &cfg_dig)?;
    let mut camadas = Vec::new();
    for l in m["layers"].as_array().ok_or("manifesto sem camadas")? {
        let d = l["digest"].as_str().ok_or("camada sem digest")?.to_string();
        eprintln!("[loader] baixando {d}");
        camadas.push((d.clone(), baixa(&mut c, &d)?));
    }
    let completo = loja::nome_completo(nome);
    let man_dig = sha256::hex(&bruto);
    let tipo = m["mediaType"]
        .as_str()
        .unwrap_or("application/vnd.oci.image.manifest.v1+json");
    let indice = format!(
        "{{\"schemaVersion\":2,\"manifests\":[{{\"mediaType\":{},\"digest\":\"sha256:{man_dig}\",\"size\":{},\"annotations\":{{\"org.opencontainers.image.ref.name\":{}}}}}]}}",
        aspas(tipo),
        bruto.len(),
        aspas(&completo)
    );
    let mut t = tar::Escritor::default();
    let mut poe = |nome: String, dados: &[u8]| {
        t.escreve(&tar::Item {
            caminho: nome,
            tipo: tar::ARQUIVO,
            mode: 0o644,
            dados: dados.to_vec(),
            ..tar::Item::default()
        });
    };
    poe("oci-layout".into(), b"{\"imageLayoutVersion\":\"1.0.0\"}");
    poe("index.json".into(), indice.as_bytes());
    poe(format!("blobs/sha256/{man_dig}"), &bruto);
    poe(
        format!("blobs/sha256/{}", cfg_dig.trim_start_matches("sha256:")),
        &config,
    );
    for (d, b) in &camadas {
        poe(
            format!("blobs/sha256/{}", d.trim_start_matches("sha256:")),
            b,
        );
    }
    let bytes = t.fecha();
    crate::imagem::le_bytes(&bytes)?;
    loja::guarda(&completo, &bytes)?;
    Ok(completo)
}

fn json(b: &[u8]) -> Result<serde_json::Value, String> {
    serde_json::from_slice(b).map_err(|e| format!("manifesto: {e}"))
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn referencias_seguem_o_docker() {
        let r = referencia("alpine").unwrap();
        assert_eq!(
            (r.registro.as_str(), r.repo.as_str(), r.etiqueta.as_str()),
            ("registry-1.docker.io", "library/alpine", "latest")
        );
        let r = referencia("ghcr.io/dono/app:2").unwrap();
        assert_eq!(
            (r.registro.as_str(), r.repo.as_str(), r.etiqueta.as_str()),
            ("ghcr.io", "dono/app", "2")
        );
        let r = referencia("dono/app").unwrap();
        assert_eq!(r.registro, "registry-1.docker.io");
        let r = referencia("localhost:5000/x").unwrap();
        assert_eq!(
            (r.registro.as_str(), r.repo.as_str()),
            ("localhost:5000", "x")
        );
    }
}
