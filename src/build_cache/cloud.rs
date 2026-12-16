//! The object stores of `--cache-from` / `--cache-to`: `s3` (AWS Signature V4), `azblob` (Shared
//! Key) and `gha` (the cache service of GitHub Actions). A store holds the manifest of
//! `remote.rs` under `manifests/<name>` and its blobs under `blobs/<hex>`.

use super::remote::Spec;
use crate::registry::{base64, http, unbase64};
use crate::sha256;
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

pub trait Store {
    /// The object, or `None` when there is none.
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String>;
    fn put(&self, name: &str, data: &[u8]) -> Result<(), String>;
    fn has(&self, name: &str) -> Result<bool, String>;
    /// The name the manifest goes by.
    fn manifest(&self) -> String;
}

/// The store `spec` names, if it is one of these.
pub fn open(spec: &Spec) -> Option<Result<Box<dyn Store>, String>> {
    match spec.kind.as_str() {
        "s3" => Some(S3::open(spec).map(|s| Box::new(s) as Box<dyn Store>)),
        "azblob" => Some(Azure::open(spec).map(|s| Box::new(s) as Box<dyn Store>)),
        "gha" => Some(Actions::open(spec).map(|s| Box::new(s) as Box<dyn Store>)),
        _ => None,
    }
}

/// The attribute, else the environment variable.
fn setting(spec: &Spec, attr: &str, variable: &str) -> String {
    match spec.get(attr) {
        "" => std::env::var(variable).unwrap_or_default(),
        v => v.to_string(),
    }
}

fn or<'a>(value: &'a str, default: &'a str) -> &'a str {
    if value.is_empty() { default } else { value }
}

fn raw_digest(data: &[u8]) -> Vec<u8> {
    let hex = sha256::hex(data);
    (0..32)
        .filter_map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok())
        .collect()
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&raw_digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner: Vec<u8> = block.iter().map(|b| b ^ 0x36).collect();
    inner.extend_from_slice(data);
    let mut outer: Vec<u8> = block.iter().map(|b| b ^ 0x5c).collect();
    outer.extend_from_slice(&raw_digest(&inner));
    raw_digest(&outer)
}

fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Percent-encoding of a path, `/` kept.
fn encoded(path: &str) -> String {
    path.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The host (with its port) and the path of a URL.
fn split(url: &str) -> (&str, String) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split_once('/')
        .map_or((rest, String::new()), |(h, p)| (h, format!("/{p}")))
}

/// The status of a `GET`, `HEAD` or `PUT` turned into the answer of a store.
fn found(url: &str, status: u32, body: Vec<u8>) -> Result<Option<Vec<u8>>, String> {
    match status {
        200..=299 => Ok(Some(body)),
        404 => Ok(None),
        _ => Err(format!(
            "{url}: HTTP {status}: {}",
            String::from_utf8_lossy(&body)
                .chars()
                .take(200)
                .collect::<String>()
        )),
    }
}

struct S3 {
    /// `scheme://host[/bucket]`.
    base: String,
    region: String,
    key: String,
    secret: String,
    token: String,
    prefix: String,
    name: String,
}

/// The signature of AWS Signature V4 for S3. `headers` are sorted, names in lower case.
fn signature(
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    payload: &str,
    region: &str,
    secret: &str,
) -> (String, String) {
    let date = headers
        .iter()
        .find(|(k, _)| *k == "x-amz-date")
        .map_or("", |(_, v)| v);
    let day = date.get(..8).unwrap_or_default();
    let names: Vec<&str> = headers.iter().map(|(k, _)| *k).collect();
    let lines: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed = names.join(";");
    let request = format!("{method}\n{path}\n\n{lines}\n{signed}\n{payload}");
    let scope = format!("{day}/{region}/s3/aws4_request");
    let text = format!(
        "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
        sha256::hex(request.as_bytes())
    );
    let mut key = hmac(format!("AWS4{secret}").as_bytes(), day.as_bytes());
    for part in [region, "s3", "aws4_request"] {
        key = hmac(&key, part.as_bytes());
    }
    let hex: String = hmac(&key, text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    (signed, hex)
}

impl S3 {
    fn open(spec: &Spec) -> Result<S3, String> {
        let bucket = setting(spec, "bucket", "AWS_BUCKET");
        if bucket.is_empty() {
            return Err("type=s3 cache needs bucket=<name>".into());
        }
        let region = setting(spec, "region", "AWS_REGION");
        let region = or(&region, "us-east-1").to_string();
        let path_style = spec.get("use_path_style") == "true";
        let endpoint = spec.get("endpoint_url").trim_end_matches('/');
        let endpoint = match endpoint {
            "" => format!("https://s3.{region}.amazonaws.com"),
            e => e.to_string(),
        };
        let base = if path_style {
            format!("{endpoint}/{bucket}")
        } else {
            let (scheme, host) = endpoint
                .split_once("://")
                .ok_or("endpoint_url: no scheme")?;
            format!("{scheme}://{bucket}.{host}")
        };
        let key = setting(spec, "access_key_id", "AWS_ACCESS_KEY_ID");
        let secret = setting(spec, "secret_access_key", "AWS_SECRET_ACCESS_KEY");
        if key.is_empty() || secret.is_empty() {
            return Err("type=s3 cache: no credentials (AWS_ACCESS_KEY_ID)".into());
        }
        Ok(S3 {
            base,
            region,
            key,
            secret,
            token: setting(spec, "session_token", "AWS_SESSION_TOKEN"),
            prefix: spec.get("prefix").to_string(),
            name: or(spec.get("name"), "buildkit").to_string(),
        })
    }

    fn call(
        &self,
        method: &str,
        name: &str,
        data: &[u8],
    ) -> Result<(String, u32, Vec<u8>), String> {
        let url = format!(
            "{}/{}",
            self.base,
            encoded(&format!("{}{name}", self.prefix))
        );
        let (host, path) = split(&url);
        let date: String = crate::engine::iso8601(epoch())
            .chars()
            .filter(|c| !matches!(c, '-' | ':'))
            .collect();
        let payload = sha256::hex(data);
        let mut headers = vec![
            ("host", host),
            ("x-amz-content-sha256", payload.as_str()),
            ("x-amz-date", date.as_str()),
        ];
        if !self.token.is_empty() {
            headers.push(("x-amz-security-token", self.token.as_str()));
        }
        let (signed, signature) = signature(
            method,
            &path,
            &headers,
            &payload,
            &self.region,
            &self.secret,
        );
        let mut extras: Vec<String> = headers[1..]
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect();
        extras.push(format!(
            "Authorization: AWS4-HMAC-SHA256 Credential={}/{}/{}/s3/aws4_request, \
             SignedHeaders={signed}, Signature={signature}",
            self.key,
            &date[..8],
            self.region,
        ));
        let (status, body) = http(method, &url, &extras, data)?;
        Ok((url, status, body))
    }
}

impl Store for S3 {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        let (url, status, body) = self.call("GET", name, &[])?;
        found(&url, status, body)
    }

    fn has(&self, name: &str) -> Result<bool, String> {
        let (url, status, body) = self.call("HEAD", name, &[])?;
        Ok(found(&url, status, body)?.is_some())
    }

    fn put(&self, name: &str, data: &[u8]) -> Result<(), String> {
        let (url, status, body) = self.call("PUT", name, data)?;
        found(&url, status, body)?.ok_or(format!("{url}: no such bucket"))?;
        Ok(())
    }

    fn manifest(&self) -> String {
        format!("manifests/{}", self.name)
    }
}

struct Azure {
    /// `https://account.blob.core.windows.net[/…]`.
    url: String,
    account: String,
    key: Vec<u8>,
    container: String,
    prefix: String,
    name: String,
}

/// `Wed, 16 Dec 2026 14:22:55 GMT`.
fn http_date(secs: u64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let iso = crate::engine::iso8601(secs);
    let month: usize = iso[5..7].parse().unwrap_or(1);
    format!(
        "{}, {} {} {} {} GMT",
        DAYS[(secs / 86400 % 7) as usize],
        &iso[8..10],
        MONTHS[month - 1],
        &iso[..4],
        &iso[11..19]
    )
}

impl Azure {
    fn open(spec: &Spec) -> Result<Azure, String> {
        let url = setting(spec, "account_url", "BUILDKIT_AZURE_STORAGE_ACCOUNT_URL");
        let url = url.trim_end_matches('/').to_string();
        if url.is_empty() {
            return Err("type=azblob cache needs account_url=<url>".into());
        }
        let account = match spec.get("account_name") {
            "" => split(&url)
                .0
                .split('.')
                .next()
                .unwrap_or_default()
                .to_string(),
            name => name.to_string(),
        };
        let secret = setting(spec, "secret_access_key", "AZURE_STORAGE_KEY");
        let key = unbase64(&secret)
            .filter(|k| !k.is_empty())
            .ok_or("type=azblob cache needs secret_access_key=<account key>")?;
        Ok(Azure {
            url,
            account,
            key,
            container: or(spec.get("container"), "buildkit-cache").to_string(),
            prefix: spec.get("prefix").to_string(),
            name: or(spec.get("name"), "buildkit").to_string(),
        })
    }

    /// One request on `path` (below the account URL), signed with the account key.
    fn call(
        &self,
        method: &str,
        path: &str,
        query: &str,
        data: &[u8],
    ) -> Result<(String, u32, Vec<u8>), String> {
        let mut url = format!("{}/{}", self.url, encoded(path));
        let blob = method == "PUT" && query.is_empty();
        let date = http_date(epoch());
        let mut ms = Vec::new();
        if blob {
            ms.push(("x-ms-blob-type", "BlockBlob"));
        }
        ms.push(("x-ms-date", date.as_str()));
        ms.push(("x-ms-version", "2021-08-06"));
        let mut resource = format!("/{}{}", self.account, split(&url).1);
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            resource.push_str(&format!("\n{}", pair.replace('=', ":")));
        }
        let length = match data.len() {
            0 => String::new(),
            n => n.to_string(),
        };
        let headers: String = ms.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let text = format!("{method}\n\n\n{length}\n\n\n\n\n\n\n\n\n{headers}{resource}");
        let mut extras: Vec<String> = ms.iter().map(|(k, v)| format!("{k}: {v}")).collect();
        extras.push(format!(
            "Authorization: SharedKey {}:{}",
            self.account,
            base64(&hmac(&self.key, text.as_bytes()))
        ));
        if !query.is_empty() {
            url = format!("{url}?{query}");
        }
        let (status, body) = http(method, &url, &extras, data)?;
        Ok((url, status, body))
    }

    fn blob(&self, name: &str) -> String {
        format!("{}/{}{name}", self.container, self.prefix)
    }
}

impl Store for Azure {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        let (url, status, body) = self.call("GET", &self.blob(name), "", &[])?;
        found(&url, status, body)
    }

    fn has(&self, name: &str) -> Result<bool, String> {
        let (url, status, body) = self.call("HEAD", &self.blob(name), "", &[])?;
        Ok(found(&url, status, body)?.is_some())
    }

    fn put(&self, name: &str, data: &[u8]) -> Result<(), String> {
        let (url, status, body) = self.call("PUT", &self.blob(name), "", data)?;
        if found(&url, status, body)?.is_some() {
            return Ok(());
        }
        // The container does not exist yet.
        let (url, status, body) = self.call("PUT", &self.container, "restype=container", &[])?;
        if status != 409 {
            found(&url, status, body)?;
        }
        let (url, status, body) = self.call("PUT", &self.blob(name), "", data)?;
        found(&url, status, body)?.ok_or(format!("{url}: no such container"))?;
        Ok(())
    }

    fn manifest(&self) -> String {
        format!("manifests/{}", self.name)
    }
}

/// The cache service of GitHub Actions (v2): entries are written once, under a key.
struct Actions {
    url: String,
    token: String,
    scope: String,
}

/// What separates these entries from those of other tools in the same service.
const VERSION: &[u8] = b"elfo build cache 1";

impl Actions {
    fn open(spec: &Spec) -> Result<Actions, String> {
        let url = setting(spec, "url_v2", "ACTIONS_RESULTS_URL");
        let token = setting(spec, "token", "ACTIONS_RUNTIME_TOKEN");
        if url.is_empty() || token.is_empty() {
            return Err(
                "type=gha cache needs ACTIONS_RESULTS_URL and ACTIONS_RUNTIME_TOKEN, as in a \
                 GitHub Actions job"
                    .into(),
            );
        }
        Ok(Actions {
            url: url.trim_end_matches('/').to_string(),
            token,
            scope: or(spec.get("scope"), "buildkit").to_string(),
        })
    }

    fn rpc(&self, method: &str, mut body: Value) -> Result<Value, String> {
        let url = format!(
            "{}/twirp/github.actions.results.api.v1.CacheService/{method}",
            self.url
        );
        body["version"] = sha256::hex(VERSION).into();
        let headers = [
            format!("Authorization: Bearer {}", self.token),
            "Content-Type: application/json".to_string(),
        ];
        let (status, answer) = http("POST", &url, &headers, body.to_string().as_bytes())?;
        match status {
            200 => serde_json::from_slice(&answer).map_err(|e| format!("{url}: {e}")),
            // `already_exists`: the entry is there.
            409 => Ok(json!({"ok": false})),
            _ => {
                found(&url, status, answer)?;
                Ok(json!({"ok": false}))
            }
        }
    }

    fn key(name: &str) -> String {
        format!("elfo-{}", name.replace('/', "-"))
    }

    /// Where the newest entry of `key` (or starting with `prefix`) is read from.
    fn url_of(&self, key: &str, prefix: &[String]) -> Result<Option<String>, String> {
        let answer = self.rpc(
            "GetCacheEntryDownloadURL",
            json!({"key": key, "restore_keys": prefix}),
        )?;
        Ok(answer["signed_download_url"]
            .as_str()
            .filter(|_| answer["ok"] == true)
            .map(str::to_string))
    }
}

impl Store for Actions {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        let key = Actions::key(name);
        // A manifest is written anew by every export: the newest of its scope.
        let prefix = if name.starts_with("manifests/") {
            vec![format!("{key}-")]
        } else {
            Vec::new()
        };
        let Some(url) = self.url_of(&key, &prefix)? else {
            return Ok(None);
        };
        let (status, body) = http("GET", &url, &[], &[])?;
        found(&url, status, body)
    }

    fn has(&self, name: &str) -> Result<bool, String> {
        Ok(!name.starts_with("manifests/") && self.url_of(&Actions::key(name), &[])?.is_some())
    }

    fn put(&self, name: &str, data: &[u8]) -> Result<(), String> {
        let mut key = Actions::key(name);
        if name.starts_with("manifests/") {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            key = format!("{key}-{now}");
        }
        let created = self.rpc("CreateCacheEntry", json!({"key": key}))?;
        let Some(url) = created["signed_upload_url"]
            .as_str()
            .filter(|_| created["ok"] == true)
        else {
            return Ok(());
        };
        let headers = ["x-ms-blob-type: BlockBlob".to_string()];
        let (status, body) = http("PUT", url, &headers, data)?;
        found(url, status, body)?.ok_or(format!("{url}: upload refused"))?;
        self.rpc(
            "FinalizeCacheEntryUpload",
            json!({"key": key, "size_bytes": data.len()}),
        )?;
        Ok(())
    }

    fn manifest(&self) -> String {
        format!("manifests/{}", self.scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_signed_as_the_aws_example() {
        // The "GET Object" example of the S3 documentation of Signature Version 4.
        let empty = sha256::hex(b"");
        let headers = [
            ("host", "examplebucket.s3.amazonaws.com"),
            ("range", "bytes=0-9"),
            ("x-amz-content-sha256", empty.as_str()),
            ("x-amz-date", "20130524T000000Z"),
        ];
        let (signed, signature) = signature(
            "GET",
            "/test.txt",
            &headers,
            &empty,
            "us-east-1",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        );
        assert_eq!(signed, "host;range;x-amz-content-sha256;x-amz-date");
        assert_eq!(
            signature,
            "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn dates_and_hmac() {
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(http_date(1_797_430_975), "Wed, 16 Dec 2026 14:22:55 GMT");
        // RFC 4231, test case 2.
        let mac = hmac(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(mac[..4], [0x5b, 0xdc, 0xc1, 0x46]);
    }
}
