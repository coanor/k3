use crate::{Error, Result, atomic, fingerprint, require};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};
use url::Url;

pub type Keys = [String; 2];
pub const MISSING: &str = "Enter both the access key ID and the secret access key.";
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    S3,
    Oss,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub provider: Provider,
    pub bucket: String,
    pub endpoint: String,
    pub region: String,
    pub prefix: String,
    pub readonly: bool,
    pub path_style: bool,
    #[serde(rename = "ref", default)]
    pub id: String,
}

fn check(ok: bool, message: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Error::Detail(message.into()))
    }
}

impl Profile {
    pub fn parse(v: &Value) -> Result<Self> {
        let mut p: Self = serde_json::from_value(v.clone())?;
        check(
            !p.name.trim().is_empty() && p.name.trim().chars().count() <= 80,
            "Enter a profile name of 1 to 80 characters.",
        )?;
        let endpoint = "Enter an HTTPS endpoint without a bucket, path or query.";
        let url = Url::parse(&p.endpoint).map_err(|_| Error::Detail(endpoint.into()))?;
        check(
            url.scheme() == "https"
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/"
                && !p.endpoint.contains(['\\', '@'])
                && !p.endpoint.contains(char::is_whitespace),
            endpoint,
        )?;
        let bucket = &p.bucket;
        check(
            (3..=63).contains(&bucket.len())
                && bucket.bytes().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'-'
                })
                && !bucket.starts_with(['.', '-'])
                && !bucket.ends_with(['.', '-'])
                && !bucket.contains(".."),
            "Enter a valid bucket name without the endpoint.",
        )?;
        check(
            !p.region.is_empty()
                && p.region
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')),
            "Enter a region such as cn-hangzhou or us-east-1.",
        )?;
        let prefix = p.prefix.trim_matches('/');
        check(
            prefix.is_empty()
                || prefix.split('/').all(|s| {
                    !matches!(s, "" | "." | "..")
                        && s.chars().all(|c| c.is_alphanumeric() || "_.-".contains(c))
                }),
            "Check the folder prefix. Use a path such as k3/.",
        )?;
        p.prefix = if prefix.is_empty() {
            "k3/".into()
        } else {
            format!("{prefix}/")
        };
        let mut identity = json!(p);
        identity
            .as_object_mut()
            .ok_or(Error::Invalid)?
            .remove("ref");
        p.id = fingerprint(&identity);
        Ok(p)
    }
}

#[derive(Default, Serialize, Deserialize, Clone)]
pub struct Config {
    pub active: String,
    pub profiles: BTreeMap<String, Profile>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub credentials: BTreeMap<String, Keys>,
}
impl Config {
    pub fn event(&self) -> Value {
        json!({"event":"profiles","active":self.active,"profiles":self.profiles})
    }
    pub fn checked(&self) -> Result<Profile> {
        let p = self.profiles.get(&self.active).ok_or(Error::Invalid)?;
        let checked = Profile::parse(&json!(p))?;
        require(checked.id == self.active)?;
        Ok(checked)
    }
    pub fn save(&self, folder: &Path) -> Result<()> {
        atomic(&folder.join("profiles.json"), self)
            .map_err(|_| Error::Detail("Cannot write the local cloud configuration.".into()))
    }
    pub fn remember(&mut self, id: &str, keys: &Keys, stored: bool) {
        if stored {
            self.credentials.remove(id);
        } else {
            self.credentials.insert(id.into(), keys.clone());
        }
    }
}

pub fn store(id: &str, keys: &Keys) -> bool {
    keyring::Entry::new("K3 cloud", id)
        .and_then(|e| e.set_password(&json!(keys).to_string()))
        .is_ok()
}
pub fn lookup(id: &str) -> Option<Keys> {
    let entry = keyring::Entry::new("K3 cloud", id).ok()?;
    if let Ok(value) = entry.get_password() {
        return serde_json::from_str(&value).ok();
    }
    // Earlier Windows builds used the service name or username@service as the target.
    #[cfg(windows)]
    for target in ["K3 cloud".to_owned(), format!("{id}@K3 cloud")] {
        let entry = keyring::Entry::new_with_target(&target, "K3 cloud", id).ok()?;
        if entry
            .get_attributes()
            .ok()
            .and_then(|attrs| attrs.get("username").cloned())
            .as_deref()
            == Some(id)
        {
            return serde_json::from_str(&entry.get_password().ok()?).ok();
        }
    }
    None
}
