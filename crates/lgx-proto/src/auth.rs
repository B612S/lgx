//! Pre-shared token handling.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::PathBuf;

pub fn config_path() -> PathBuf {
    if let Some(base) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(base).join("lgx").join("token");
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("lgx").join("token")
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(|h| PathBuf::from(h).join("AppData/Roaming"))
            })
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("lgx").join("token")
    }
}

#[cfg(not(windows))]
fn restrict(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    if path.exists() {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

#[cfg(windows)]
fn restrict(_path: &std::path::Path) {}

fn open_private(path: &std::path::Path) -> io::Result<std::fs::File> {
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
    }
    #[cfg(windows)]
    {
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
    }
}

fn write_private(path: &std::path::Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = open_private(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    restrict(path);
    Ok(())
}

fn read_private(path: &std::path::Path) -> Option<String> {
    restrict(path);
    std::fs::read_to_string(path).ok()
}

#[derive(Clone, Debug)]
pub struct Credentials {
    pub id: String,
    pub token: String,
}

fn harden() {
    restrict(&config_path());
}

/// Client credentials. One line is the legacy global token (`default`);
/// two lines are `<id>` and `<token>`.
pub fn load_credentials() -> Option<Credentials> {
    harden();
    let text = read_private(&config_path())?;
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next()?.to_string();
    match lines.next() {
        None => Some(Credentials {
            id: "default".to_string(),
            token: first,
        }),
        Some(second) => {
            if first.is_empty() || second.is_empty() {
                None
            } else {
                Some(Credentials {
                    id: first,
                    token: second.to_string(),
                })
            }
        }
    }
}

pub fn save_credentials(id: &str, token: &str) -> io::Result<()> {
    save_two(id, token)
}

fn save_two(id: &str, token: &str) -> io::Result<()> {
    write_private(&config_path(), format!("{id}\n{token}\n").as_bytes())
}

pub fn load() -> Option<String> {
    harden();
    read_private(&config_path())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn save(token: &str) -> io::Result<()> {
    write_private(&config_path(), format!("{token}\n").as_bytes())
}

fn random_hex(bytes: usize) -> String {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut buf = vec![0u8; bytes];
    SystemRandom::new()
        .fill(&mut buf)
        .expect("lgx: system CSPRNG unavailable");
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// 128-bit one-time pairing code.
pub fn generate() -> String {
    random_hex(16)
}

/// 256-bit long-term client token.
pub fn generate_token() -> String {
    random_hex(32)
}

/// Constant-time comparison.
pub fn eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_have_full_entropy_length() {
        let code = generate();
        let token = generate_token();
        assert_eq!(code.len(), 32);
        assert_eq!(token.len(), 64);
        assert!(code.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(generate_token(), generate_token());
    }

    #[test]
    fn constant_time_eq() {
        assert!(eq("abc", "abc"));
        assert!(!eq("abc", "abd"));
        assert!(!eq("abc", "ab"));
    }
}
