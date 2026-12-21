//! Private reconnect identity scoped to one node. Never send it over cleartext.
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::path::Path;

pub(super) fn key(settings: &Path, endpoint: &str) -> io::Result<String> {
    let dir = settings.with_file_name("guest-keys");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{:x}.key", Sha256::digest(endpoint.as_bytes())));
    let mut bytes = [0u8; 32];
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(mut f) => {
            getrandom::fill(&mut bytes).map_err(|_| io::Error::other("no system randomness"))?;
            f.write_all(&bytes)?;
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let mut f = std::fs::File::open(&path)?;
            if f.metadata()?.len() != 32 {
                return Err(io::Error::other("invalid guest key"));
            }
            f.read_exact(&mut bytes)?;
        }
        Err(e) => return Err(e),
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_per_endpoint() {
        let dir = std::env::temp_dir().join(format!("multi-guest-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        let settings = dir.join("settings.ini");
        let a = key(&settings, "wss://one").unwrap();
        assert_eq!(a.len(), 64);
        assert_eq!(a, key(&settings, "wss://one").unwrap());
        assert_ne!(a, key(&settings, "wss://two").unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
