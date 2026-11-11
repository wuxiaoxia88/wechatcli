//! Generic-password storage. Source files survive any failed write/read-back.
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};
pub const SERVICE: &str = "wechatcli";
pub trait KeyStore {
    fn get(&self, account: &str) -> Result<Option<Vec<u8>>>;
    fn set(&self, account: &str, value: &[u8]) -> Result<()>;
}
pub struct Keychain;
#[cfg(target_os = "macos")]
impl KeyStore for Keychain {
    fn get(&self, account: &str) -> Result<Option<Vec<u8>>> {
        use security_framework::passwords::{generic_password, PasswordOptions};
        match generic_password(PasswordOptions::new_generic_password(SERVICE, account)) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.code() == -25300 => Ok(None),
            Err(_) => bail!("Keychain 读取失败；请解锁登录钥匙串后重试"),
        }
    }
    fn set(&self, account: &str, value: &[u8]) -> Result<()> {
        security_framework::passwords::set_generic_password(SERVICE, account, value)
            .map_err(|_| anyhow::anyhow!("Keychain 写入失败；请解锁登录钥匙串后重试"))
    }
}
#[cfg(not(target_os = "macos"))]
impl KeyStore for Keychain {
    fn get(&self, _: &str) -> Result<Option<Vec<u8>>> {
        bail!("需要 macOS Keychain")
    }
    fn set(&self, _: &str, _: &[u8]) -> Result<()> {
        bail!("需要 macOS Keychain")
    }
}
pub fn account_hash(db_dir: &Path) -> String {
    format!(
        "{:x}",
        Sha256::digest(
            db_dir
                .parent()
                .unwrap_or(db_dir)
                .as_os_str()
                .as_encoded_bytes()
        )
    )
}
fn account(db_dir: &Path, rel: &str) -> Result<String> {
    let rel = rel.replace('\\', "/");
    if rel == "__index__"
        || rel.is_empty()
        || Path::new(&rel).is_absolute()
        || rel.split('/').any(|s| s == ".." || s.is_empty())
    {
        bail!("数据库相对路径无效");
    }
    Ok(format!("{}/{}", account_hash(db_dir), rel))
}
fn index(db_dir: &Path) -> String {
    format!("{}/__index__", account_hash(db_dir))
}
pub fn read_all(store: &impl KeyStore, db_dir: &Path) -> Result<BTreeMap<String, String>> {
    let paths: Vec<String> = match store.get(&index(db_dir))? {
        Some(v) => serde_json::from_slice(&v).context("Keychain 索引格式错误")?,
        None => vec![],
    };
    let mut keys = BTreeMap::new();
    for rel in paths {
        let bytes = store
            .get(&account(db_dir, &rel)?)?
            .context("Keychain 索引对应密钥缺失")?;
        let key = String::from_utf8(bytes).context("Keychain 密钥格式错误")?;
        validate(&key)?;
        keys.insert(rel, key);
    }
    Ok(keys)
}
fn validate(key: &str) -> Result<()> {
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("密钥格式无效")
    }
    Ok(())
}
pub fn write_all(
    store: &impl KeyStore,
    db_dir: &Path,
    keys: &BTreeMap<String, String>,
) -> Result<()> {
    // Validate everything before the first mutation.
    for (rel, key) in keys {
        account(db_dir, rel)?;
        validate(key)?;
    }
    let mut paths: Vec<String> = match store.get(&index(db_dir))? {
        Some(v) => serde_json::from_slice(&v).context("Keychain 索引格式错误")?,
        None => vec![],
    };
    for (rel, key) in keys {
        let name = account(db_dir, rel)?;
        store.set(&name, key.as_bytes())?;
        if store.get(&name)?.as_deref() != Some(key.as_bytes()) {
            bail!("Keychain 密钥读回校验失败")
        }
        paths.push(rel.replace('\\', "/"));
    }
    paths.sort();
    paths.dedup();
    let bytes = serde_json::to_vec(&paths)?;
    store.set(&index(db_dir), &bytes)?;
    if store.get(&index(db_dir))?.as_deref() != Some(bytes.as_slice()) {
        bail!("Keychain 索引读回校验失败")
    }
    Ok(())
}
pub fn parse_keys(value: &serde_json::Value) -> Result<BTreeMap<String, String>> {
    let obj = value.as_object().context("密钥文件格式错误")?;
    let mut keys = BTreeMap::new();
    for (rel, v) in obj {
        if rel.starts_with('_') {
            continue;
        }
        let key = v
            .as_str()
            .or_else(|| v.get("enc_key").and_then(|v| v.as_str()))
            .context("密钥条目格式错误")?;
        validate(key)?;
        keys.insert(rel.replace('\\', "/"), key.to_string());
    }
    Ok(keys)
}
/// Used only after dropping sudo privileges to the invoking user.
pub fn stage_pending(db_dir: &Path, path: &Path, keys: &BTreeMap<String, String>) -> Result<()> {
    for (rel, key) in keys {
        account(db_dir, rel)?;
        validate(key)?;
    }
    let mut value = serde_json::to_value(keys)?;
    value["_account"] = serde_json::json!(account_hash(db_dir));
    crate::disk::atomic_write(path, serde_json::to_vec_pretty(&value)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn migrate_file(store: &impl KeyStore, db_dir: &Path, path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path)?).context("密钥文件格式错误")?;
    if let Some(hash) = value.get("_account").and_then(|v| v.as_str()) {
        if hash != account_hash(db_dir) {
            bail!("待迁移密钥所属账号与配置不同；请恢复取钥时的配置后重试")
        }
    }
    let keys = parse_keys(&value)?;
    write_all(store, db_dir, &keys)?;
    std::fs::remove_file(path)?;
    Ok(())
}
pub fn is_root() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}
pub fn startup() -> Result<()> {
    if is_root() {
        return Ok(());
    }
    let cfg_path = crate::config::cli_dir().join("config.json");
    if !cfg_path.exists() {
        return Ok(());
    }
    let cfg = crate::config::load_config()?;
    // Old files first; freshly extracted pending keys take precedence.
    let pending = crate::config::cli_dir().join("pending_keys.json");
    if cfg.keys_file != pending {
        migrate_file(&Keychain, &cfg.db_dir, &cfg.keys_file)?;
    }
    let legacy = crate::config::cli_dir().join("all_keys.json");
    if legacy != cfg.keys_file {
        migrate_file(&Keychain, &cfg.db_dir, &legacy)?;
    }
    migrate_file(
        &Keychain,
        &cfg.db_dir,
        &crate::config::cli_dir().join("pending_keys.json"),
    )?;
    Ok(())
}
pub fn load_keys(db_dir: &Path) -> Result<BTreeMap<String, String>> {
    if is_root() {
        bail!("请以普通用户运行以访问登录钥匙串")
    }
    read_all(&Keychain, db_dir)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    #[derive(Default)]
    struct Memory {
        values: RefCell<BTreeMap<String, Vec<u8>>>,
        fail: bool,
        corrupt: bool,
    }
    impl KeyStore for Memory {
        fn get(&self, a: &str) -> Result<Option<Vec<u8>>> {
            if self.corrupt {
                return Ok(None);
            }
            Ok(self.values.borrow().get(a).cloned())
        }
        fn set(&self, a: &str, v: &[u8]) -> Result<()> {
            if self.fail {
                bail!("injected")
            }
            self.values.borrow_mut().insert(a.into(), v.into());
            Ok(())
        }
    }
    #[test]
    fn roundtrip_merge_and_account_isolation() {
        let s = Memory::default();
        let p = Path::new("/synthetic/account/db_storage");
        let k = BTreeMap::from([("contact/contact.db".into(), "ab".repeat(32))]);
        write_all(&s, p, &k).unwrap();
        assert_eq!(read_all(&s, p).unwrap(), k);
        write_all(
            &s,
            p,
            &BTreeMap::from([("session/session.db".into(), "cd".repeat(32))]),
        )
        .unwrap();
        assert_eq!(read_all(&s, p).unwrap().len(), 2);
        assert!(read_all(&s, Path::new("/synthetic/other/db_storage"))
            .unwrap()
            .is_empty());
        assert!(s.values.borrow().keys().all(|a| !a.contains("account")));
        assert!(account(p, "../bad").is_err());
    }
    #[test]
    fn migration_keeps_source_on_failure_then_removes_after_verified_retry() {
        let tmp = std::env::temp_dir().join(format!("m1b-keys-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let path = tmp.join("pending_keys.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({"test.db":{"enc_key":"ab".repeat(32)}}))
                .unwrap(),
        )
        .unwrap();
        for s in [
            Memory {
                fail: true,
                ..Default::default()
            },
            Memory {
                corrupt: true,
                ..Default::default()
            },
        ] {
            assert!(migrate_file(&s, &tmp, &path).is_err());
            assert!(path.exists());
        }
        let s = Memory::default();
        migrate_file(&s, &tmp, &path).unwrap();
        assert!(!path.exists());
        assert_eq!(read_all(&s, &tmp).unwrap().len(), 1);
        std::fs::remove_dir_all(tmp).unwrap();
    }
    #[test]
    fn pending_is_private_and_bound_to_the_extracted_account() {
        let root = std::env::temp_dir().join(format!("m1b-stage-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let db = root.join("account/db_storage");
        let path = root.join("pending_keys.json");
        let keys = BTreeMap::from([("test.db".into(), "ab".repeat(32))]);
        stage_pending(&db, &path, &keys).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let store = Memory::default();
        assert!(migrate_file(&store, &root.join("other/db_storage"), &path).is_err());
        assert!(path.exists());
        assert!(store.values.borrow().is_empty());
        migrate_file(&store, &db, &path).unwrap();
        assert_eq!(read_all(&store, &db).unwrap(), keys);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn malformed_source_and_missing_indexed_secret_fail_explicitly() {
        let store = Memory::default();
        let db = Path::new("/synthetic/malformed/db_storage");
        assert!(parse_keys(&serde_json::json!({"test.db":"bad"})).is_err());
        assert!(write_all(
            &store,
            db,
            &BTreeMap::from([("__index__".into(), "ab".repeat(32))])
        )
        .is_err());
        store.set(&index(db), br#"["test.db"]"#).unwrap();
        assert!(read_all(&store, db).is_err());
    }
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "真实登录 Keychain；在非沙箱普通用户终端运行 cargo test -p wx-core real_keychain -- --ignored"]
    fn real_keychain() {
        let rel = format!("{}/synthetic.db", std::process::id());
        let p = Path::new("/synthetic/keychain-test/db_storage");
        let a = account(p, &rel).unwrap();
        let value = "ab".repeat(32);
        Keychain.set(&a, value.as_bytes()).unwrap();
        let result = Keychain.get(&a).unwrap();
        security_framework::passwords::delete_generic_password(SERVICE, &a).unwrap();
        assert_eq!(result.as_deref(), Some(value.as_bytes()));
    }
}
