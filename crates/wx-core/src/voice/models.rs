//! Pinned model installation; no archive paths or audio files are unpacked.
use crate::Error;
use anyhow::{bail, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
pub const MODEL_ID: &str = "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17";
pub const URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17.tar.bz2";
const ARCHIVE_SHA: &str = "7d1efa2138a65b0b488df37f8b89e3d91a60676e416f515b952358d83dfd347e";
const FILES: [(&str, u64, &str); 2] = [
    (
        "model.int8.onnx",
        239233841,
        "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51",
    ),
    (
        "tokens.txt",
        315894,
        "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc",
    ),
];
pub fn missing() -> Error {
    let mut e = Error::new("asr_model_missing", "SenseVoice 模型未安装或校验失败");
    e.hint = Some("wx asr install".into());
    e
}
fn hash(path: &Path) -> Result<String> {
    let mut h = Sha256::new();
    let mut f = File::open(path)?;
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}
pub fn verify(dir: &Path) -> Result<()> {
    for (name, size, sha) in FILES {
        let path = dir.join(name);
        let m = fs::symlink_metadata(&path).map_err(|_| missing())?;
        if !m.is_file() || m.len() != size || hash(&path).map_err(|_| missing())? != sha {
            return Err(missing().into());
        }
    }
    Ok(())
}
pub fn status(root: &Path) -> serde_json::Value {
    let dir = root.join(MODEL_ID);
    let size: u64 = FILES
        .iter()
        .filter_map(|(n, _, _)| fs::metadata(dir.join(n)).ok().map(|m| m.len()))
        .sum();
    serde_json::json!({"model_id":MODEL_ID,"installed":FILES.iter().all(|(n,_,_)|dir.join(n).is_file()),"size":size,"verified":verify(&dir).is_ok()})
}
struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn copy_checked(mut input: impl Read, path: &Path, max: u64) -> Result<()> {
    let mut f = File::create(path)?;
    let mut buf = [0u8; 65536];
    let mut size = 0;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > max {
            bail!("model input exceeds expected size");
        }
        f.write_all(&buf[..n])?;
    }
    f.sync_all()?;
    Ok(())
}
/// `root` is models/, explicitly supplied so tests never touch the user's data directory.
pub fn install(root: &Path, from: Option<&Path>) -> Result<()> {
    fs::create_dir_all(root)?;
    // Exclusive directory serializes installers without touching state.db or the daemon.
    let lock = root.join(format!("{MODEL_ID}.install.partial"));
    fs::create_dir(&lock)
        .map_err(|_| Error::new("asr_install_busy", "已有模型安装任务，或上次安装被强制终止"))?;
    let result = install_locked(root, from);
    let _ = fs::remove_dir_all(lock);
    result.map_err(|e| {
        if e.downcast_ref::<Error>().is_some() {
            e
        } else {
            Error::new(
                "asr_install_failed",
                "模型下载、读取或 SHA256 校验失败；可用 --from 离线安装",
            )
            .into()
        }
    })
}
fn install_locked(root: &Path, from: Option<&Path>) -> Result<()> {
    let dir = root.join(MODEL_ID);
    fs::create_dir_all(&dir)?;
    let parts: Vec<_> = FILES
        .iter()
        .map(|(n, _, _)| Cleanup(dir.join(format!("{n}.partial"))))
        .collect();
    let archive = Cleanup(root.join(format!("{MODEL_ID}.tar.bz2.partial")));
    if let Some(source) = from.filter(|p| p.is_dir()) {
        for ((name, size, _), part) in FILES.iter().zip(&parts) {
            copy_checked(File::open(source.join(name))?, &part.0, *size)?;
        }
    } else {
        if let Some(source) = from {
            copy_checked(File::open(source)?, &archive.0, 163002883)?;
        } else {
            eprintln!("Downloading SenseVoice (163002883 bytes)...");
            let response = ureq::AgentBuilder::new()
                .timeout(std::time::Duration::from_secs(600))
                .build()
                .get(URL)
                .call()?;
            let mut input = response.into_reader();
            let mut f = File::create(&archive.0)?;
            let mut buf = [0u8; 65536];
            let mut total = 0u64;
            let mut reported = 0;
            loop {
                let n = input.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                total += n as u64;
                if total > 163002883 {
                    bail!("model archive too large");
                }
                f.write_all(&buf[..n])?;
                if total / (8 * 1024 * 1024) > reported {
                    reported = total / (8 * 1024 * 1024);
                    eprintln!("{total}/163002883 bytes");
                }
            }
            f.sync_all()?;
        }
        if hash(&archive.0)? != ARCHIVE_SHA {
            bail!("model archive SHA256 mismatch");
        }
        let mut ar = tar::Archive::new(bzip2::read::BzDecoder::new(File::open(&archive.0)?));
        let mut found = std::collections::BTreeSet::new();
        for entry in ar.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            for ((name, size, _), part) in FILES.iter().zip(&parts) {
                if path == Path::new(MODEL_ID).join(name) {
                    if !entry.header().entry_type().is_file() || !found.insert(*name) {
                        bail!("invalid model archive entry");
                    }
                    copy_checked(&mut entry, &part.0, *size)?;
                }
            }
        }
        if found.len() != FILES.len() {
            bail!("model archive missing files");
        }
    }
    for ((_, size, sha), part) in FILES.iter().zip(&parts) {
        if fs::metadata(&part.0)?.len() != *size || hash(&part.0)? != *sha {
            bail!("model SHA256 mismatch");
        }
    }
    for ((name, _, _), part) in FILES.iter().zip(&parts) {
        fs::rename(&part.0, dir.join(name))?;
    }
    // Carry the model's independent license attribution alongside the weights.
    fs::write(dir.join("LICENSE"),"SenseVoiceSmall / Alibaba FunAudioLLM. Model weights: https://github.com/modelscope/FunASR/blob/main/MODEL_LICENSE\nOriginal package LICENSE: Ref to https://github.com/modelscope/FunASR?tab=readme-ov-file#license\n")?;
    verify(&dir)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_offline_install_cleans_partials() {
        let f = crate::testutil::Fixture::new();
        let root = f.root.join("models");
        let source = f.root.join("offline");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("model.int8.onnx"), b"bad").unwrap();
        fs::write(source.join("tokens.txt"), b"bad").unwrap();
        assert!(install(&root, Some(&source)).is_err());
        assert!(!status(&root)["verified"].as_bool().unwrap());
        assert!(fs::read_dir(root.join(MODEL_ID)).unwrap().next().is_none());
        assert_eq!(
            Error::from_anyhow(&verify(&source).unwrap_err()).code,
            "asr_model_missing"
        );
    }
}

#[cfg(test)]
mod local_acceptance {
    use super::*;
    #[test]
    #[ignore = "Requires the pinned download in /tmp/wechatcli-models"]
    fn real_model_offline_install() {
        let root = Path::new("/tmp/wechatcli-models")
            .join(format!("install-check-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let result = (|| -> Result<()> {
            install(
                &root,
                Some(Path::new("/tmp/wechatcli-models/sensevoice.tar.bz2")),
            )?;
            assert_eq!(status(&root)["verified"], true);
            install(
                &root,
                Some(&Path::new("/tmp/wechatcli-models").join(MODEL_ID)),
            )?;
            assert_eq!(status(&root)["verified"], true);
            assert!(!root.join(format!("{MODEL_ID}.tar.bz2.partial")).exists());
            Ok(())
        })();
        fs::remove_dir_all(root).unwrap();
        result.unwrap();
    }
}
