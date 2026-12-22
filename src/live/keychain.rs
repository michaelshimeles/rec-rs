//! Stream keys and account sign-ins live in the macOS Keychain (generic
//! passwords), never in the settings file or logs.

use anyhow::{Result, anyhow};
use security_framework::passwords;

/// Keychain item names: what a secret is for.
pub const STREAM_KEY: &str = "rec-rs stream key";
pub const ACCOUNT: &str = "rec-rs account";

/// Self-test hook: REC_TEST_SECRETS=FILE keeps secrets in a JSON file
/// instead, for runs where the Keychain is locked. Test secrets only.
fn test_file() -> Option<std::path::PathBuf> {
    std::env::var_os("REC_TEST_SECRETS").map(Into::into)
}

fn with_test_file<R>(path: &std::path::Path, f: impl FnOnce(&mut std::collections::BTreeMap<String, String>) -> R) -> Result<R> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let r = f(&mut all);
    std::fs::write(path, serde_json::to_string(&all)?)?;
    Ok(r)
}

pub fn read(item: &str, name: &str) -> Option<String> {
    if let Some(p) = test_file() {
        return with_test_file(&p, |all| all.get(&format!("{item}/{name}")).cloned()).ok()?;
    }
    passwords::get_generic_password(item, name).ok().and_then(|b| String::from_utf8(b).ok())
}

pub fn write(item: &str, name: &str, secret: &str) -> Result<()> {
    if let Some(p) = test_file() {
        return with_test_file(&p, |all| drop(all.insert(format!("{item}/{name}"), secret.into())));
    }
    passwords::set_generic_password(item, name, secret.as_bytes()).map_err(|e| anyhow!("Keychain: {e}"))
}

pub fn remove(item: &str, name: &str) -> Result<()> {
    if let Some(p) = test_file() {
        return with_test_file(&p, |all| drop(all.remove(&format!("{item}/{name}"))));
    }
    passwords::delete_generic_password(item, name).map_err(|e| anyhow!("Keychain: {e}"))
}

/// Keychain account for a destination (service id or server URL).
pub fn account(dest: &str) -> String {
    dest.trim().trim_end_matches('/').to_string()
}

pub fn get(dest: &str) -> Option<String> {
    read(STREAM_KEY, &account(dest))
}

pub fn set(dest: &str, key: &str) -> Result<()> {
    write(STREAM_KEY, &account(dest), key)
}

pub fn delete(dest: &str) -> Result<()> {
    remove(STREAM_KEY, &account(dest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let dest = format!("rec-rs-test://{}", std::process::id());
        // A login over SSH has a locked Keychain: nothing to test there.
        if let Err(e) = set(&dest, "sk_live_123") {
            assert!(e.to_string().contains("interaction is not allowed"), "{e}");
            eprintln!("skipped: {e}");
            return;
        }
        assert_eq!(get(&dest).as_deref(), Some("sk_live_123"));
        set(&dest, "sk_live_456").unwrap();
        assert_eq!(get(&dest).as_deref(), Some("sk_live_456"));
        delete(&dest).unwrap();
        assert_eq!(get(&dest), None);
    }
}
