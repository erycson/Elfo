//! The client of the cache service of GitHub Actions, both its versions, as BuildKit's
//! (`tonistiigi/go-actions-cache`) talks to it: entries are written once under a key, and read
//! by a key or by the newest of those it starts.

use super::remote::Spec;
use crate::registry::{http, unbase64};
use crate::sha256;
use serde_json::{Value, json};

/// The second version of the service (`url_v2`) or the first (`url`).
pub struct Service {
    url: String,
    token: String,
    v2: bool,
    /// The namespace of the entries: all of a client's share one.
    version: String,
}

/// The version field of the entries BuildKit writes and reads.
pub fn buildkit_version() -> String {
    sha256::hex(b"|go-actionscache-1.0")
}

/// The attribute, else the environment variable.
fn setting(spec: &Spec, attr: &str, variable: &str) -> String {
    match spec.get(attr) {
        "" => std::env::var(variable).unwrap_or_default(),
        v => v.to_string(),
    }
}

impl Service {
    pub fn open(spec: &Spec, version: String) -> Result<Service, String> {
        let token = setting(spec, "token", "ACTIONS_RUNTIME_TOKEN");
        let forced = spec.get("version");
        let v2_url = match forced {
            "1" => String::new(),
            _ => match spec.get("url") {
                "" => setting(spec, "url_v2", "ACTIONS_RESULTS_URL"),
                _ => spec.get("url_v2").to_string(),
            },
        };
        let (url, v2) = match v2_url.is_empty() {
            false => (v2_url, true),
            true => {
                let url = setting(spec, "url", "ACTIONS_CACHE_URL");
                let v2 = forced == "2"
                    || (forced.is_empty()
                        && url.contains("results-receiver.actions.githubusercontent.com"));
                (url, v2)
            }
        };
        if url.is_empty() || token.is_empty() {
            return Err(
                "type=gha cache needs ACTIONS_RESULTS_URL (or ACTIONS_CACHE_URL) and \
                 ACTIONS_RUNTIME_TOKEN, as in a GitHub Actions job"
                    .into(),
            );
        }
        Ok(Service {
            url: url.trim_end_matches('/').to_string(),
            token,
            v2,
            version,
        })
    }

    /// The scopes the token grants and whether each may be written: its `ac` claim.
    pub fn scopes(&self) -> Result<Vec<(String, bool)>, String> {
        scopes(&self.token).ok_or_else(|| {
            "type=gha cache: the token is not a runtime token of GitHub Actions".to_string()
        })
    }

    fn headers(&self, content: &str) -> Vec<String> {
        vec![
            format!("Authorization: Bearer {}", self.token),
            format!("Content-Type: {content}"),
            "Accept: application/json;api-version=6.0-preview.1".to_string(),
        ]
    }

    /// The status and the JSON answer of one request to the service.
    fn call(&self, method: &str, path: &str, body: &[u8]) -> Result<(u32, Value), String> {
        let url = match self.v2 {
            true => format!(
                "{}/twirp/github.actions.results.api.v1.CacheService/{path}",
                self.url
            ),
            false => format!("{}/_apis/artifactcache/{path}", self.url),
        };
        let (status, answer) = http(method, &url, &self.headers("application/json"), body)?;
        let text = String::from_utf8_lossy(&answer);
        // An entry that exists: 409, or what the first version answers with a 400.
        let exists = status == 409 || text.contains("ArtifactCacheItemAlreadyExists");
        match status {
            _ if exists => Ok((409, Value::Null)),
            200..=299 if text.trim().is_empty() => Ok((status, Value::Null)),
            200..=299 => serde_json::from_slice(&answer)
                .map(|v| (status, v))
                .map_err(|e| format!("{url}: {e}")),
            404 => Ok((status, Value::Null)),
            _ => Err(format!(
                "{url}: HTTP {status}: {}",
                text.chars().take(200).collect::<String>()
            )),
        }
    }

    /// The key and the address of the entry `keys[0]`, else of the newest whose key one of
    /// `keys` starts.
    pub fn find(&self, keys: &[&str]) -> Result<Option<(String, String)>, String> {
        let text = |v: &Value| v.as_str().filter(|t| !t.is_empty()).map(str::to_string);
        if self.v2 {
            let body = json!({"key": keys[0], "restore_keys": keys, "version": self.version});
            let (_, answer) = self.call(
                "POST",
                "GetCacheEntryDownloadURL",
                body.to_string().as_bytes(),
            )?;
            if answer["ok"] != true {
                return Ok(None);
            }
            let matched = text(&answer["matched_key"]).unwrap_or_else(|| keys[0].to_string());
            return Ok(text(&answer["signed_download_url"]).map(|url| (matched, url)));
        }
        let query = format!(
            "cache?keys={}&version={}",
            escaped(&keys.join(",")),
            self.version
        );
        let (_, answer) = self.call("GET", &query, &[])?;
        Ok(text(&answer["cacheKey"]).zip(text(&answer["archiveLocation"])))
    }

    pub fn download(&self, url: &str) -> Result<Option<Vec<u8>>, String> {
        let (status, body) = http("GET", url, &[], &[])?;
        match status {
            200..=299 => Ok(Some(body)),
            404 => Ok(None),
            _ => Err(format!("{url}: HTTP {status}")),
        }
    }

    /// The entry of `key` itself.
    pub fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        match self.find(&[key])? {
            Some((_, url)) => self.download(&url),
            None => Ok(None),
        }
    }

    /// Writes the entry `key`; `false` when there is one already.
    pub fn save(&self, key: &str, data: &[u8]) -> Result<bool, String> {
        if self.v2 {
            let body = json!({"key": key, "version": self.version}).to_string();
            let (_, created) = self.call("POST", "CreateCacheEntry", body.as_bytes())?;
            let Some(url) = created["signed_upload_url"]
                .as_str()
                .filter(|_| created["ok"] == true)
            else {
                return Ok(false);
            };
            let headers = ["x-ms-blob-type: BlockBlob".to_string()];
            let (status, _) = http("PUT", url, &headers, data)?;
            if !(200..300).contains(&status) {
                return Err(format!("{url}: upload refused, HTTP {status}"));
            }
            let body =
                json!({"key": key, "size_bytes": data.len(), "version": self.version}).to_string();
            let (_, done) = self.call("POST", "FinalizeCacheEntryUpload", body.as_bytes())?;
            return match done["ok"] == true {
                true => Ok(true),
                false => Err(format!("type=gha cache: {key} was not committed")),
            };
        }
        let body = json!({"key": key, "version": self.version}).to_string();
        let (status, reserved) = self.call("POST", "caches", body.as_bytes())?;
        if status == 409 {
            return Ok(false);
        }
        let id = reserved["cacheId"]
            .as_u64()
            .ok_or_else(|| format!("type=gha cache: {key} was not reserved"))?;
        let mut at = 0;
        for chunk in data.chunks(32 << 20) {
            let url = format!("{}/_apis/artifactcache/caches/{id}", self.url);
            let mut headers = self.headers("application/octet-stream");
            headers.push(format!(
                "Content-Range: bytes {at}-{}/*",
                at + chunk.len() - 1
            ));
            let (status, _) = http("PATCH", &url, &headers, chunk)?;
            if !(200..300).contains(&status) {
                return Err(format!("{url}: upload refused, HTTP {status}"));
            }
            at += chunk.len();
        }
        let body = json!({"size": data.len()}).to_string();
        let (status, _) = self.call("POST", &format!("caches/{id}"), body.as_bytes())?;
        match status {
            200..=299 => Ok(true),
            _ => Err(format!("type=gha cache: {key} was not committed")),
        }
    }

    /// Writes a new value of `key` as `key#<n>`, one past the newest, as BuildKit's
    /// `SaveMutable`: a read by `key` finds it.
    pub fn save_newest(&self, key: &str, data: &[u8]) -> Result<(), String> {
        let prefix = format!("{key}#");
        let newest = self
            .find(&[&prefix])?
            .and_then(|(matched, _)| matched.strip_prefix(&prefix)?.parse::<u64>().ok())
            .unwrap_or(0);
        // A number another export holds is passed over.
        for n in newest + 1..newest + 20 {
            if self.save(&format!("{prefix}{n}"), data)? {
                return Ok(());
            }
        }
        Err(format!("type=gha cache: could not write {key}"))
    }
}

/// Percent-encoding of the value of a query.
fn escaped(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The `ac` claim of a JSON Web Token: `[{"Scope": …, "Permission": …}]`.
fn scopes(token: &str) -> Option<Vec<(String, bool)>> {
    let claims = token.split('.').nth(1)?.replace('-', "+").replace('_', "/");
    let claims: Value = serde_json::from_slice(&unbase64(&claims)?).ok()?;
    let list: Value = serde_json::from_str(claims["ac"].as_str()?).ok()?;
    list.as_array()?
        .iter()
        .map(|s| {
            let write = s["Permission"].as_u64()? & 2 != 0;
            Some((s["Scope"].as_str()?.to_string(), write))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_are_the_ac_claim_of_the_token() {
        let claims = br#"{"ac":"[{\"Scope\":\"refs/heads/main\",\"Permission\":3},{\"Scope\":\"b\",\"Permission\":1}]"}"#;
        let token = format!("x.{}.y", crate::registry::base64(claims));
        assert_eq!(
            scopes(&token),
            Some(vec![("refs/heads/main".into(), true), ("b".into(), false)])
        );
        assert_eq!(scopes("runtime"), None);
    }
}
