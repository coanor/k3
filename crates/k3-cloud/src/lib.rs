//! Native cloud storage for K3 projects. All disk and network I/O runs off the UI thread.
mod content;
mod profile;
mod provider;
mod restore;
mod session;
mod transfer;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
pub use session::{Worker, start};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("Invalid project content")]
    Invalid,
    #[error("The project has changed")]
    Changed,
    #[error("Transfer interrupted")]
    Interrupted,
    #[error("Conflicting changes")]
    Conflict(Vec<String>),
    #[error("{0}")]
    Detail(String),
    #[error("{0}")]
    Network(String),
    #[error("Cannot access local storage")]
    Io(#[from] io::Error),
    #[error("Invalid JSON")]
    Json(#[from] serde_json::Error),
}
type Result<T> = std::result::Result<T, Error>;

fn require(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Error::Invalid) }
}
fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

// Preserve the previous worker's sorted, ASCII-only JSON for profile IDs and checkpoints.
fn fingerprint(value: &Value) -> String {
    use std::fmt::Write as _;
    let mut sorted = value.clone();
    sorted.sort_all_objects();
    let mut encoded = String::new();
    for unit in sorted.to_string().encode_utf16() {
        if unit < 127 {
            encoded.push(char::from_u32(u32::from(unit)).unwrap_or_default());
        } else {
            let _ = write!(encoded, "\\u{unit:04x}");
        }
    }
    digest(encoded.as_bytes())
}
fn load<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e.into()),
    }
}
fn atomic(path: &Path, value: &impl Serialize) -> Result<()> {
    let dir = path.parent().ok_or(Error::Invalid)?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, value)?;
    tmp.flush()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}
#[cfg(test)]
mod tests;
