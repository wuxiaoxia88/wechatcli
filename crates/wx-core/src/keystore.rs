//! Generic-password storage. Source files survive any failed write/read-back.
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};
pub const SERVICE: &str = "wechatcli";
pub trait KeyStore {
    fn get(&self, account: &str) -> Result<Option<Vec<u8>>>;
    fn set(&self, account: &str, value: &[u8]) -> Result<()>;
    fn delete(&self, account: &str) -> Result<()>;
}
pub struct Keychain;
#[cfg(target_os = "macos")]
impl KeyStore for Keychain {
    fn delete(&self, account: &str) -> Result<()> {
        prepare_access()?;
        let account = account.to_owned();
        bounded(access_timeout(), move || {
            match security_framework::passwords::delete_generic_password(SERVICE, &account) {
                Ok(()) => Ok(()),
                Err(e) if e.code() == -25300 => Ok(()),
                Err(e) => Err(keychain_error(e.code())),
            }
        })
    }
    fn get(&self, account: &str) -> Result<Option<Vec<u8>>> {
        prepare_access()?;
        let account = account.to_owned();
        bounded(access_timeout(), move || {
            use security_framework::passwords::{generic_password, PasswordOptions};
            match generic_password(PasswordOptions::new_generic_password(SERVICE, &account)) {
                Ok(v) => Ok(Some(v)),
                Err(e) if e.code() == -25300 => Ok(None),
                Err(e) => Err(keychain_error(e.code())),
            }
        })
    }
    fn set(&self, account: &str, value: &[u8]) -> Result<()> {
        prepare_access()?;
        let account = account.to_owned();
        let value = value.to_vec();
        bounded(access_timeout(), move || {
            security_framework::passwords::set_generic_password(SERVICE, &account, &value)
                .map_err(|e| keychain_error(e.code()))
        })
    }
}
#[cfg(target_os = "windows")]
impl KeyStore for Keychain {
    fn delete(&self, account: &str) -> Result<()> {
        let path = crate::config::cli_dir().join("keys.dpapi");
        vault_delete(&path, account, dpapi_protect, dpapi_unprotect)
    }
    fn get(&self, account: &str) -> Result<Option<Vec<u8>>> {
        let path = crate::config::cli_dir().join("keys.dpapi");
        vault_get(&path, account, dpapi_unprotect)
    }
    fn set(&self, account: &str, value: &[u8]) -> Result<()> {
        let path = crate::config::cli_dir().join("keys.dpapi");
        vault_set(&path, account, value, dpapi_protect, dpapi_unprotect)
    }
}

#[cfg(target_os = "windows")]
fn dpapi_protect(plain: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: standard Win32 DPAPI call; output buffer is freed via LocalFree.
    unsafe {
        CryptProtectData(
            &input,
            windows::core::PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|_| crate::Error::new("keychain_unavailable", "Windows DPAPI 加密密钥失败"))?;
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let encrypted = slice.to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as *mut core::ffi::c_void));
        Ok(encrypted)
    }
}

#[cfg(target_os = "windows")]
fn dpapi_unprotect(cipher: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: cipher.len() as u32,
        pbData: cipher.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: standard Win32 DPAPI call; output buffer is freed via LocalFree.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|_| {
            crate::Error::new(
                "keychain_auth_required",
                "Windows DPAPI 无法解密密钥（请确认使用同一 Windows 用户）",
            )
        })?;
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let plain = slice.to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as *mut core::ffi::c_void));
        Ok(plain)
    }
}

/// Platform-agnostic encrypted vault envelope helper (used by Windows DPAPI and tests).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn vault_read_map(
    path: &Path,
    unprotect: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let raw = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e.into()),
    };
    if raw.is_empty() {
        return Ok(BTreeMap::new());
    }
    let plain = unprotect(&raw)?;
    serde_json::from_slice(&plain).context("密钥库密文格式无效")
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn vault_get(
    path: &Path,
    account: &str,
    unprotect: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<Option<Vec<u8>>> {
    let mut map = vault_read_map(path, unprotect)?;
    Ok(map.remove(account))
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn vault_set(
    path: &Path,
    account: &str,
    value: &[u8],
    protect: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    unprotect: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<()> {
    let mut map = vault_read_map(path, unprotect)?;
    map.insert(account.to_owned(), value.to_vec());
    let plain = serde_json::to_vec(&map)?;
    let cipher = protect(&plain)?;
    crate::disk::atomic_write(path, cipher)
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn vault_delete(
    path: &Path,
    account: &str,
    protect: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    unprotect: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<()> {
    let mut map = vault_read_map(path, unprotect)?;
    if map.remove(account).is_none() {
        return Ok(());
    }
    if map.is_empty() {
        let _ = std::fs::remove_file(path);
        return Ok(());
    }
    let plain = serde_json::to_vec(&map)?;
    let cipher = protect(&plain)?;
    crate::disk::atomic_write(path, cipher)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
impl KeyStore for Keychain {
    fn delete(&self, _: &str) -> Result<()> {
        bail!("当前平台不支持系统密钥库")
    }
    fn get(&self, _: &str) -> Result<Option<Vec<u8>>> {
        bail!("当前平台不支持系统密钥库")
    }
    fn set(&self, _: &str, _: &[u8]) -> Result<()> {
        bail!("当前平台不支持系统密钥库")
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
#[derive(serde::Serialize, serde::Deserialize)]
struct Bundle {
    version: u32,
    wechat_version: String,
    keys: BTreeMap<String, String>,
}
fn save(store: &impl KeyStore, db_dir: &Path, keys: BTreeMap<String, String>) -> Result<()> {
    let bytes = serde_json::to_vec(&Bundle {
        version: 1,
        wechat_version: crate::config::wechat_version(),
        keys: keys.clone(),
    })?;
    let name = account_hash(db_dir);
    store.set(&name, &bytes)?;
    if store.get(&name)?.as_deref() != Some(bytes.as_slice()) {
        bail!("Keychain 读回校验失败")
    }
    crate::config::update_key_paths(
        &crate::config::cli_dir().join("config.json"),
        db_dir,
        keys.into_keys().collect(),
    )?;
    Ok(())
}
pub fn read_all(store: &impl KeyStore, db_dir: &Path) -> Result<BTreeMap<String, String>> {
    let existing = store.get(&account_hash(db_dir))?;
    let mut keys = if let Some(bytes) = existing.as_ref() {
        let bundle: Bundle = serde_json::from_slice(bytes).context("Keychain 条目格式错误")?;
        if bundle.version != 1 {
            bail!("Keychain 条目版本不支持")
        }
        bundle.keys
    } else {
        BTreeMap::new()
    };
    use std::io::IsTerminal;
    if existing.is_none() && (std::io::stdin().is_terminal() || std::io::stdout().is_terminal()) {
        eprintln!("即将迁移，可能出现多次钥匙串授权，请选择‘始终允许’");
    }
    if let Some(bytes) = store.get(&index(db_dir))? {
        let paths: Vec<String> = serde_json::from_slice(&bytes).context("Keychain 索引格式错误")?;
        for rel in &paths {
            let Some(bytes) = store.get(&account(db_dir, rel)?)? else {
                if existing.is_some() && keys.contains_key(rel) {
                    continue;
                }
                bail!("Keychain 索引对应密钥缺失");
            };
            let key = String::from_utf8(bytes).context("Keychain 密钥格式错误")?;
            validate(&key)?;
            keys.entry(rel.replace('\\', "/")).or_insert(key);
        }
        save(store, db_dir, keys.clone())?;
        for rel in paths {
            store.delete(&account(db_dir, &rel)?)?;
        }
        store.delete(&index(db_dir))?;
    }
    for (rel, key) in &keys {
        account(db_dir, rel)?;
        validate(key)?;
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
    for (rel, key) in keys {
        account(db_dir, rel)?;
        validate(key)?;
    }
    let mut merged = read_all(store, db_dir)?;
    merged.extend(keys.iter().map(|(p, k)| (p.replace('\\', "/"), k.clone())));
    save(store, db_dir, merged)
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
fn pending_value(db_dir: &Path, keys: &BTreeMap<String, String>) -> Result<serde_json::Value> {
    for (rel, key) in keys {
        account(db_dir, rel)?;
        validate(key)?;
    }
    let mut value = serde_json::to_value(keys)?;
    value["_account"] = serde_json::json!(account_hash(db_dir));
    Ok(value)
}

const MAX_HANDOFF: u64 = 1024 * 1024;

/// Typed so the CLI shows the reason; messages never contain key material.
fn handoff_error(message: &str) -> anyhow::Error {
    crate::Error::new("invalid_argument", message).into()
}

pub fn emit_pending(
    db_dir: &Path,
    keys: &BTreeMap<String, String>,
    mut out: impl std::io::Write,
) -> Result<()> {
    if !(!keys.is_empty()) {
        return Err(handoff_error("未获得可交接的密钥"));
    }
    let mut line = serde_json::to_vec(&pending_value(db_dir, keys)?)?;
    line.push(b'\n');
    if !(line.len() as u64 <= MAX_HANDOFF) {
        return Err(handoff_error("交接数据超过 1 MiB"));
    }
    out.write_all(&line)?;
    out.flush()?;
    Ok(())
}

pub fn import_stdin(db_dir: &Path, input: impl std::io::Read) -> Result<()> {
    let keys = read_handoff(db_dir, input, is_root())?;
    write_all(&Keychain, db_dir, &keys)
}

fn read_handoff(
    db_dir: &Path,
    input: impl std::io::Read,
    root: bool,
) -> Result<BTreeMap<String, String>> {
    use std::io::Read;
    if !(!root) {
        return Err(handoff_error("请以普通用户身份导入"));
    }
    let mut bytes = Vec::new();
    input.take(MAX_HANDOFF + 1).read_to_end(&mut bytes)?;
    if !(bytes.len() as u64 <= MAX_HANDOFF) {
        return Err(handoff_error("交接数据超过 1 MiB"));
    }
    let mut keys: BTreeMap<String, String> =
        serde_json::from_slice(&bytes).map_err(|_| handoff_error("交接数据格式错误"))?;
    if !(keys.remove("_account") == Some(account_hash(db_dir))) {
        return Err(handoff_error("交接账号与配置不符"));
    }
    if !(!keys.is_empty()) {
        return Err(handoff_error("交接数据缺少密钥"));
    }
    crate::config::validate_key_paths(&keys.keys().cloned().collect::<Vec<_>>())?;
    for (rel, key) in &keys {
        account(db_dir, rel)?;
        validate(key)?;
    }
    Ok(keys)
}

/// Used only after dropping sudo privileges to the invoking user.
pub fn stage_pending(db_dir: &Path, path: &Path, keys: &BTreeMap<String, String>) -> Result<()> {
    let value = pending_value(db_dir, keys)?;
    crate::disk::atomic_write(path, serde_json::to_vec_pretty(&value)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn migrate_file(store: &impl KeyStore, db_dir: &Path, path: &Path) -> Result<()> {
    if !path.try_exists()? {
        return Ok(());
    }
    let value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path)?).context("密钥文件格式错误")?;
    if (value.get("_account").is_some() || path.ends_with("pending_keys.json"))
        && value.get("_account").and_then(|v| v.as_str()) != Some(account_hash(db_dir).as_str())
    {
        bail!("待迁移密钥所属账号与配置不同；请恢复取钥时的配置后重试")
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
    let keys = read_all_bounded(Keychain, cfg.db_dir.clone(), access_timeout())?;
    crate::config::update_key_paths(&cfg_path, &cfg.db_dir, keys.into_keys().collect())?;
    Ok(())
}
pub fn load_keys(db_dir: &Path) -> Result<BTreeMap<String, String>> {
    if is_root() {
        bail!("请以普通用户运行以访问登录钥匙串")
    }
    read_all_bounded(Keychain, db_dir.to_owned(), access_timeout())
}
// Bound the entire read, including legacy migration, rather than each item alone.
fn read_all_bounded(
    store: impl KeyStore + Send + 'static,
    db_dir: std::path::PathBuf,
    timeout: std::time::Duration,
) -> Result<BTreeMap<String, String>> {
    bounded(timeout, move || read_all(&store, &db_dir))
}
pub const AUTH_HINT: &str = "在终端运行 wx keychain authorize，并在弹框中选择“始终允许”";
pub fn auth_required() -> crate::Error {
    let mut e = crate::Error::new("keychain_auth_required", "钥匙串需要授权");
    e.hint = Some(AUTH_HINT.into());
    e
}
pub fn configure_interaction(allow: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    if !allow {
        let guard =
            security_framework::os::macos::keychain::SecKeychain::disable_user_interaction()
                .map_err(|_| anyhow::anyhow!("无法关闭钥匙串交互"))?;
        // Process-wide policy: never restore interaction in a background process.
        std::mem::forget(guard);
    }
    Ok(())
}
/// 非交互进程 10 秒兜底；交互终端里用户可能要逐个点授权弹框
/// （迁移旧条目时多达十几次），放宽到 5 分钟。
fn access_timeout() -> std::time::Duration {
    use std::io::IsTerminal;
    let interactive = std::env::var_os("WX_DAEMON_MODE").is_none()
        && (std::io::stdin().is_terminal() || std::io::stdout().is_terminal());
    std::time::Duration::from_secs(if interactive { 300 } else { 10 })
}
fn bounded<T: Send + 'static>(
    timeout: std::time::Duration,
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(timeout)
        .map_err(|_| crate::Error::new("keychain_timeout", "钥匙串访问超时"))?
}
pub fn authorize() -> Result<()> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() && !std::io::stdout().is_terminal() {
        return Err(auth_required().into());
    }
    let cfg = crate::config::load_config()?;
    if load_keys(&cfg.db_dir)?.is_empty() {
        return Err(crate::Error::new("missing_key", "钥匙串条目不存在").into());
    }
    println!("已授权\n程序重新编译或升级后可能需要再次授权");
    Ok(())
}

#[cfg(target_os = "macos")]
fn prepare_access() -> Result<()> {
    use std::io::IsTerminal;
    configure_interaction(
        std::env::var_os("WX_DAEMON_MODE").is_none()
            && (std::io::stdin().is_terminal() || std::io::stdout().is_terminal()),
    )
}
#[cfg(target_os = "macos")]
fn keychain_error(code: i32) -> anyhow::Error {
    // -25308 errSecInteractionNotAllowed；-25293 errSecAuthFailed：
    // 真机验证（2026-11-12）：禁用交互且签名不匹配 ACL 时返回后者。
    if code == -25308 || code == -25293 {
        auth_required().into()
    } else {
        let mut err = crate::Error::new(
            "keychain_unavailable",
            "钥匙串操作失败；请确认登录钥匙串已解锁后重试",
        );
        err.details = serde_json::json!({ "os_status": code });
        err.into()
    }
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
        corrupt_bundle: bool,
    }
    impl KeyStore for Memory {
        fn delete(&self, a: &str) -> Result<()> {
            self.values.borrow_mut().remove(a);
            Ok(())
        }
        fn get(&self, a: &str) -> Result<Option<Vec<u8>>> {
            if self.corrupt || (self.corrupt_bundle && !a.contains('/')) {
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
        assert_eq!(s.values.borrow().len(), 1);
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
            serde_json::to_vec(&serde_json::json!({"_account":account_hash(&tmp),"test.db":{"enc_key":"ab".repeat(32)}}))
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
    fn handoff_is_bounded_and_account_bound() {
        let db = Path::new("synthetic/db_storage");
        let keys = BTreeMap::from([("test.db".into(), "ab".repeat(32))]);
        let mut line = vec![];
        emit_pending(db, &keys, &mut line).unwrap();
        assert_eq!(line.iter().filter(|&&b| b == b'\n').count(), 1);
        assert!(read_handoff(db, &line[..], false).is_ok_and(|k| k == keys));
        assert!(read_handoff(db, &line[..], true).is_err());
        assert!(read_handoff(Path::new("other/db_storage"), &line[..], false).is_err());
        let bad = serde_json::json!({"_account":account_hash(db),"test.db":"z".repeat(64)});
        assert!(read_handoff(db, bad.to_string().as_bytes(), false).is_err());
        assert!(read_handoff(db, b"{}".as_slice(), false).is_err());
        line.resize(MAX_HANDOFF as usize, b' ');
        assert!(read_handoff(db, &line[..], false).is_ok());
        line.push(b' ');
        assert!(read_handoff(db, &line[..], false).is_err());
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
    #[test]
    fn failed_legacy_migration_keeps_every_old_entry() {
        let db = Path::new("/synthetic/migration-failure/db_storage");
        for store in [
            Memory {
                fail: true,
                ..Default::default()
            },
            Memory {
                corrupt_bundle: true,
                ..Default::default()
            },
        ] {
            store
                .values
                .borrow_mut()
                .insert(index(db), br#"["one.db"]"#.to_vec());
            store
                .values
                .borrow_mut()
                .insert(account(db, "one.db").unwrap(), "ab".repeat(32).into_bytes());
            assert!(read_all(&store, db).is_err());
            assert!(store.values.borrow().contains_key(&index(db)));
            assert!(store
                .values
                .borrow()
                .contains_key(&account(db, "one.db").unwrap()));
        }
        let store = Memory::default();
        store.set(&index(db), br#"["one.db"]"#).unwrap();
        store
            .set(&account(db, "one.db").unwrap(), "ab".repeat(32).as_bytes())
            .unwrap();
        assert_eq!(read_all(&store, db).unwrap().len(), 1);
        assert_eq!(store.values.borrow().len(), 1);
    }
    #[test]
    fn legacy_migration_verifies_before_deletion_and_retries_partial_cleanup() {
        let store = Memory::default();
        let db = Path::new("/synthetic/migration/db_storage");
        let keys: BTreeMap<String, String> = BTreeMap::from([
            ("one.db".into(), "ab".repeat(32)),
            ("two.db".into(), "cd".repeat(32)),
        ]);
        for (rel, key) in &keys {
            store
                .set(&account(db, rel).unwrap(), key.as_bytes())
                .unwrap();
        }
        store.set(&index(db), br#"["one.db","two.db"]"#).unwrap();
        // Simulate a previous successful bundle verification and interrupted cleanup.
        save(&store, db, keys.clone()).unwrap();
        store.delete(&account(db, "one.db").unwrap()).unwrap();
        assert_eq!(read_all(&store, db).unwrap(), keys);
        assert_eq!(store.values.borrow().len(), 1);
        write_all(
            &store,
            db,
            &BTreeMap::from([("one.db".into(), "ef".repeat(32))]),
        )
        .unwrap();
        let merged = read_all(&store, db).unwrap();
        assert_eq!(merged["one.db"], "ef".repeat(32));
        assert_eq!(merged["two.db"], keys["two.db"]);
    }
    #[test]
    fn startup_read_times_out_with_blocking_store() {
        struct BlockingStore;
        impl KeyStore for BlockingStore {
            fn get(&self, _: &str) -> Result<Option<Vec<u8>>> {
                std::thread::sleep(std::time::Duration::from_millis(200));
                Ok(None)
            }
            fn set(&self, _: &str, _: &[u8]) -> Result<()> {
                unreachable!()
            }
            fn delete(&self, _: &str) -> Result<()> {
                unreachable!()
            }
        }
        let start = std::time::Instant::now();
        let error = read_all_bounded(
            BlockingStore,
            "/synthetic/startup/db_storage".into(),
            std::time::Duration::from_millis(10),
        )
        .unwrap_err();
        assert_eq!(crate::Error::from_anyhow(&error).code, "keychain_timeout");
        assert!(start.elapsed() < std::time::Duration::from_millis(150));
    }
    #[test]
    fn timeout_is_bounded_and_has_specific_error() {
        let start = std::time::Instant::now();
        let error = bounded(std::time::Duration::from_millis(5), || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            Ok(())
        })
        .unwrap_err();
        assert_eq!(crate::Error::from_anyhow(&error).code, "keychain_timeout");
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(auth_required().hint.as_deref(), Some(AUTH_HINT));
    }
    #[test]
    fn dpapi_vault_envelope_roundtrip_and_cleanup() {
        let f = crate::testutil::Fixture::new();
        let vault = f.root.join("keys.dpapi");
        let protect =
            |plain: &[u8]| -> Result<Vec<u8>> { Ok(plain.iter().map(|b| b ^ 0x5A).collect()) };
        let unprotect =
            |cipher: &[u8]| -> Result<Vec<u8>> { Ok(cipher.iter().map(|b| b ^ 0x5A).collect()) };
        assert_eq!(vault_get(&vault, "acct-1", unprotect).unwrap(), None);
        vault_set(&vault, "acct-1", b"synthetic-payload", protect, unprotect).unwrap();
        // Raw file must not store plaintext payload directly.
        let disk = std::fs::read(&vault).unwrap();
        assert!(!disk.windows(9).any(|w| w == b"synthetic"));
        assert_eq!(
            vault_get(&vault, "acct-1", unprotect).unwrap().as_deref(),
            Some(b"synthetic-payload".as_slice())
        );
        vault_delete(&vault, "acct-1", protect, unprotect).unwrap();
        assert!(!vault.exists());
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
