use crate::{
    Error, Result,
    profile::{Keys, MISSING, Profile, Provider},
    require,
};
use reqsign_aliyun_oss as oss;
use reqsign_aws_v4 as aws;
use reqsign_core::{Context, Signer};
use reqsign_crypto_rustcrypto::RustCryptoProvider;
use serde::Deserialize;
use std::time::Duration;
use ureq::http::{HeaderMap, Request};
use url::Url;
use uuid::Uuid;

#[cfg(test)]
mod tests;

pub trait Store: Sync {
    fn list(&self, prefix: &str) -> Result<Vec<String>>;
    fn read(&self, key: &str, limit: u64) -> Result<Vec<u8>>;
    fn create(&self, key: &str, bytes: &[u8]) -> Result<()>;
    fn delete(&self, key: &str) -> Result<()>;
}

enum Signing {
    Oss(Signer<oss::Credential>),
    S3(Signer<aws::Credential>),
}

pub struct Bucket {
    profile: Profile,
    endpoint: Url,
    keys: Keys,
    signing: Signing,
    agent: ureq::Agent,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase")]
struct Page {
    contents: Vec<Object>,
    is_truncated: bool,
    next_continuation_token: String,
}
#[derive(Deserialize)]
struct Object {
    #[serde(rename = "Key")]
    key: String,
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase")]
struct Failure {
    code: String,
    request_id: String,
    #[serde(rename = "EC")]
    ec: String,
}

const PERMISSIONS: &str = "Check permissions for this operation on the bucket and prefix.";
const SIGNATURE: &str = "Check the access key ID, secret and region.";
const ENDPOINT: &str = "Check the bucket name, endpoint and region.";
const NETWORK: &str = "Cannot connect. Check the endpoint, DNS and network.";
const TLS: &str = "TLS failed. Check the endpoint and its certificate.";
const TIMEOUT: &str = "The request timed out. Check the endpoint and network.";

fn network(op: &str, error: &ureq::Error) -> Error {
    // A TLS handshake can also surface through std::io::Error. Only expose known
    // error categories, since the error text may include request data.
    let (hint, reason) = match error {
        ureq::Error::Timeout(_) => (TIMEOUT, "Timeout"),
        ureq::Error::HostNotFound => (NETWORK, "HostNotFound"),
        ureq::Error::Tls(_) => (TLS, "TLS"),
        ureq::Error::Rustls(e) => tls_failure(e),
        ureq::Error::Io(e) => {
            if let Some(tls) = e
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<rustls::Error>())
            {
                tls_failure(tls)
            } else if e.kind() == std::io::ErrorKind::TimedOut {
                (TIMEOUT, "Timeout")
            } else {
                return Error::Network(format!("{NETWORK}\n{op} · {:?}", e.kind()));
            }
        }
        _ => (NETWORK, "ConnectionFailed"),
    };
    Error::Network(format!("{hint}\n{op} · {reason}"))
}

fn tls_failure(error: &rustls::Error) -> (&'static str, &'static str) {
    if matches!(error, rustls::Error::InvalidCertificate(_)) {
        (TLS, "InvalidCertificate")
    } else {
        (TLS, "TLS")
    }
}

fn service_error(op: &str, status: u16, headers: &HeaderMap, body: &[u8], keys: &Keys) -> Error {
    let err: Failure = quick_xml::de::from_reader(body).unwrap_or_default();
    let hint = match err.code.as_str() {
        "InvalidAccessKeyId" | "SignatureDoesNotMatch" | "InvalidSecurityToken" => SIGNATURE,
        "NoSuchBucket"
        | "PermanentRedirect"
        | "InvalidBucketName"
        | "AuthorizationHeaderMalformed" => ENDPOINT,
        "AccessDenied" => PERMISSIONS,
        _ if status == 403 => PERMISSIONS,
        _ if status == 404 || (300..400).contains(&status) => ENDPOINT,
        _ => "Cloud connection test failed.",
    };
    // Never display the response message, request URL, authorization headers or SDK error text.
    let mut detail = format!("{hint}\n{op} · HTTP {status}");
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    };
    let request = if !err.request_id.is_empty() {
        &err.request_id
    } else if headers.contains_key("x-oss-request-id") {
        header("x-oss-request-id")
    } else {
        header("x-amz-request-id")
    };
    for (label, v) in [
        ("", err.code.as_str()),
        (
            "EC ",
            if err.ec.is_empty() {
                header("x-oss-ec")
            } else {
                &err.ec
            },
        ),
        ("Request ID ", request),
    ] {
        if (1..=64).contains(&v.len())
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && !keys.iter().any(|k| v.contains(k))
        {
            detail.push_str(" · ");
            detail.push_str(label);
            detail.push_str(v);
        }
    }
    if status >= 500 || matches!(status, 408 | 429) {
        Error::Network(detail)
    } else {
        Error::Detail(detail)
    }
}

impl Bucket {
    pub fn new(profile: Profile, keys: Keys) -> Result<Self> {
        let [id, secret] = &keys;
        if id.trim().is_empty() || secret.trim().is_empty() || id.chars().any(char::is_control) {
            return Err(Error::Detail(MISSING.into()));
        }
        let mut endpoint = Url::parse(&profile.endpoint).map_err(|_| Error::Invalid)?;
        if profile.provider == Provider::S3 && profile.path_style {
            endpoint.set_path(&format!("{}/", profile.bucket));
        } else {
            let domain = endpoint
                .domain()
                .ok_or_else(|| Error::Detail(ENDPOINT.into()))?;
            endpoint
                .set_host(Some(&format!("{}.{domain}", profile.bucket)))
                .map_err(|_| Error::Invalid)?;
        }
        let context = Context::new().with_crypto(RustCryptoProvider::new());
        let signing = match profile.provider {
            Provider::Oss => Signing::Oss(Signer::new(
                context,
                oss::StaticCredentialProvider::new(id, secret),
                oss::RequestSigner::new(&profile.bucket)
                    .with_region(&profile.region)
                    .with_signing_version(oss::SigningVersion::V4),
            )),
            Provider::S3 => Signing::S3(Signer::new(
                context,
                aws::StaticCredentialProvider::new(id, secret),
                aws::RequestSigner::new("s3", &profile.region),
            )),
        };
        let agent = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(8)))
            .timeout_global(Some(Duration::from_secs(45)))
            .build()
            .into();
        Ok(Self {
            profile,
            endpoint,
            keys,
            signing,
            agent,
        })
    }

    fn request<'a>(
        &self,
        method: &str,
        key: &str,
        query: &[(&str, &str)],
        body: &'a [u8],
    ) -> Result<Request<&'a [u8]>> {
        require(method == "GET" || !self.profile.readonly)?;
        let mut url = self.endpoint.clone();
        if !key.is_empty() {
            // A key returned by ListObjects must not escape the configured prefix.
            require(
                key.split('/')
                    .all(|part| !matches!(part, "." | "..") && !part.contains(['%', '\\'])),
            )?;
            url.set_path(&format!(
                "{}{}{key}",
                self.endpoint.path(),
                self.profile.prefix
            ));
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut builder = Request::builder().method(method).uri(url.as_str());
        if self.profile.provider == Provider::Oss {
            // Sign Host before ureq adds it. OSS rejects an empty AdditionalHeaders (0002-00000209).
            builder = builder.header("host", url.authority());
        }
        if method == "PUT" {
            builder = builder.header("content-type", "application/octet-stream");
            builder = match self.profile.provider {
                Provider::Oss => builder.header("x-oss-forbid-overwrite", "true"),
                Provider::S3 => builder.header("if-none-match", "*"),
            };
        }
        let (mut parts, bytes) = builder.body(body).map_err(|_| Error::Invalid)?.into_parts();
        match &self.signing {
            Signing::Oss(s) => pollster::block_on(s.sign(&mut parts, None)),
            Signing::S3(s) => pollster::block_on(s.sign(&mut parts, None)),
        }
        .map_err(|_| Error::Detail(SIGNATURE.into()))?;
        Ok(Request::from_parts(parts, bytes))
    }
    fn send(&self, op: &str, request: Request<&[u8]>, limit: u64) -> Result<Vec<u8>> {
        let mut response = self.agent.run(request).map_err(|e| network(op, &e))?;
        let status = response.status();
        if !status.is_success() {
            if op == "PutObject" && matches!(status.as_u16(), 409 | 412) {
                return Err(Error::Changed);
            }
            let bytes = response
                .body_mut()
                .with_config()
                .limit(64 << 10)
                .read_to_vec()
                .unwrap_or_default();
            return Err(service_error(
                op,
                status.as_u16(),
                response.headers(),
                &bytes,
                &self.keys,
            ));
        }
        response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|e| network(op, &e))
    }

    pub fn test(&self) -> Result<()> {
        let keys = self.list("projects/")?;
        if self.profile.readonly {
            if let Some(first) = keys.first() {
                self.read(first, 16 << 20)?;
            }
            return Ok(());
        }
        let key = format!("probe/{}", Uuid::new_v4());
        self.create(&key, b"K3")?;
        let result = self.read(&key, 4).and_then(|data| {
            if data != b"K3" {
                return Err(Error::Detail(
                    "GetObject returned different test data.".into(),
                ));
            }
            match self.create(&key, b"error") {
                Err(Error::Changed) => Ok(()),
                Ok(()) => Err(Error::Detail(
                    "The bucket did not enforce conditional writes.".into(),
                )),
                Err(e) => Err(e),
            }
        });
        self.delete(&key)?;
        result
    }
}

impl Store for Bucket {
    fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let full = format!("{}{prefix}", self.profile.prefix);
        let mut token = String::new();
        let mut keys = Vec::new();
        loop {
            let mut query = vec![("list-type", "2"), ("prefix", &full)];
            if !token.is_empty() {
                query.push(("continuation-token", &token));
            }
            let bytes = self.send(
                "ListObjectsV2",
                self.request("GET", "", &query, &[])?,
                8 << 20,
            )?;
            let page: Page = quick_xml::de::from_reader(bytes.as_slice()).map_err(|_| {
                Error::Detail("Cloud connection test failed.\nListObjectsV2 · Invalid XML".into())
            })?;
            for entry in page.contents {
                require(entry.key.starts_with(&full))?;
                keys.push(entry.key[self.profile.prefix.len()..].to_owned());
            }
            if !page.is_truncated {
                return Ok(keys);
            }
            require(
                !page.next_continuation_token.is_empty() && page.next_continuation_token != token,
            )?;
            token = page.next_continuation_token;
        }
    }
    fn read(&self, key: &str, limit: u64) -> Result<Vec<u8>> {
        self.send("GetObject", self.request("GET", key, &[], &[])?, limit)
    }
    fn create(&self, key: &str, bytes: &[u8]) -> Result<()> {
        self.send("PutObject", self.request("PUT", key, &[], bytes)?, 64 << 10)?;
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<()> {
        self.send(
            "DeleteObject",
            self.request("DELETE", key, &[], &[])?,
            64 << 10,
        )?;
        Ok(())
    }
}
