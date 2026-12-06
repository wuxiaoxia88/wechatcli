//! PaddleOCR ONNX model and dynamic ONNX Runtime library installer (Strategy A).
//!
//! Files live under `~/.wechatcli/models/ocr/<MODEL_ID>/`:
//! - `det.onnx`  (PP-OCRv4 mobile detection model)
//! - `rec.onnx`  (PP-OCRv4 mobile Chinese+English recognition model)
//! - `keys.txt`  (PaddleOCR character dictionary, one character per line)
//! - platform ONNX Runtime dynamic library (`libonnxruntime.dylib` / `onnxruntime.dll` / `libonnxruntime.so`)
//!   (optional in directory if `ORT_DYLIB_PATH` is explicitly configured).
use crate::Error;
use anyhow::{bail, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub const MODEL_ID: &str = "ppocr-v4-mobile";

/// Default RapidOCR / PaddleOCR PP-OCRv4 mobile ONNX mirrors (Apache-2.0):
/// HuggingFace primary + ModelScope v3.0.0 fallback for mainland China networks.
pub const DET_URLS: [&str; 2] = [
    "https://huggingface.co/SWHL/RapidOCR/resolve/main/PP-OCRv4/ch_PP-OCRv4_det_infer.onnx",
    "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.0.0/onnx/PP-OCRv4/det/ch_PP-OCRv4_det_infer.onnx",
];
pub const REC_URLS: [&str; 2] = [
    "https://huggingface.co/SWHL/RapidOCR/resolve/main/PP-OCRv4/ch_PP-OCRv4_rec_infer.onnx",
    "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.0.0/onnx/PP-OCRv4/rec/ch_PP-OCRv4_rec_infer.onnx",
];
pub const KEYS_URLS: [&str; 2] = [
    "https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/release/2.7/ppocr/utils/ppocr_keys_v1.txt",
    "https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/main/ppocr/utils/ppocr_keys_v1.txt",
];

const MAX_MODEL_BYTES: u64 = 128 * 1024 * 1024;
const MAX_KEYS_BYTES: u64 = 2 * 1024 * 1024;
const MAX_DYLIB_BYTES: u64 = 256 * 1024 * 1024;

pub const REQUIRED_FILES: [&str; 3] = ["det.onnx", "rec.onnx", "keys.txt"];

pub fn ort_dylib_filename() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "libonnxruntime.dylib"
    }
    #[cfg(target_os = "windows")]
    {
        "onnxruntime.dll"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "libonnxruntime.so"
    }
}

pub fn model_dir(models_root: &Path) -> PathBuf {
    models_root.join("ocr").join(MODEL_ID)
}

pub fn resolve_ort_dylib(dir: &Path) -> Option<PathBuf> {
    if let Ok(env_path) = std::env::var("ORT_DYLIB_PATH") {
        let p = PathBuf::from(env_path.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let bundled = dir.join(ort_dylib_filename());
    if bundled.is_file() {
        return Some(bundled);
    }
    #[cfg(target_os = "macos")]
    {
        for candidate in [
            "/opt/homebrew/opt/onnxruntime/lib/libonnxruntime.dylib",
            "/usr/local/opt/onnxruntime/lib/libonnxruntime.dylib",
        ] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

pub fn missing() -> Error {
    let mut e = Error::new(
        "ocr_model_missing",
        "PaddleOCR 模型或 ONNX Runtime 动态库未安装或校验失败",
    );
    e.hint = Some("wx ocr install（或使用 --from <本地目录> 离线安装）".into());
    e
}

fn sha256_file(path: &Path) -> Result<String> {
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

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Manifest {
    model_id: String,
    files: std::collections::BTreeMap<String, (u64, String)>,
}

pub fn verify(dir: &Path) -> Result<()> {
    for name in REQUIRED_FILES {
        let p = dir.join(name);
        let m = fs::symlink_metadata(&p).map_err(|_| missing())?;
        if !m.is_file() || m.len() == 0 {
            return Err(missing().into());
        }
    }
    if resolve_ort_dylib(dir).is_none() {
        return Err(missing().into());
    }
    let manifest_path = dir.join("manifest.json");
    if manifest_path.is_file() {
        let manifest: Manifest =
            serde_json::from_slice(&fs::read(&manifest_path).map_err(|_| missing())?)
                .map_err(|_| missing())?;
        if manifest.model_id != MODEL_ID {
            return Err(missing().into());
        }
        for (name, (expected_len, expected_sha)) in &manifest.files {
            let p = dir.join(name);
            let m = fs::symlink_metadata(&p).map_err(|_| missing())?;
            if !m.is_file()
                || m.len() != *expected_len
                || sha256_file(&p).map_err(|_| missing())? != *expected_sha
            {
                return Err(missing().into());
            }
        }
    }
    Ok(())
}

pub fn status(models_root: &Path) -> serde_json::Value {
    let dir = model_dir(models_root);
    let mut size: u64 = 0;
    for name in REQUIRED_FILES
        .iter()
        .copied()
        .chain(std::iter::once(ort_dylib_filename()))
    {
        if let Ok(m) = fs::metadata(dir.join(name)) {
            size += m.len();
        }
    }
    let models_present = REQUIRED_FILES.iter().all(|n| dir.join(n).is_file());
    let ort_dylib = resolve_ort_dylib(&dir);
    serde_json::json!({
        "model_id": MODEL_ID,
        "installed": models_present && ort_dylib.is_some(),
        "models_present": models_present,
        "ort_runtime_ready": ort_dylib.is_some(),
        "size": size,
        "verified": verify(&dir).is_ok(),
    })
}

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn copy_checked(mut input: impl Read, path: &Path, max: u64) -> Result<u64> {
    let mut f = File::create(path)?;
    let mut buf = [0u8; 65536];
    let mut size = 0u64;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > max {
            bail!("ocr model input exceeds expected size");
        }
        f.write_all(&buf[..n])?;
    }
    if size == 0 {
        bail!("ocr model input is empty");
    }
    f.sync_all()?;
    Ok(size)
}

fn download_any(urls: &[&str], path: &Path, max: u64) -> Result<u64> {
    let mut last_err = None;
    for url in urls {
        match ureq::get(url).call() {
            Ok(resp) => match copy_checked(resp.into_reader(), path, max) {
                Ok(size) => return Ok(size),
                Err(e) => last_err = Some(e),
            },
            Err(e) => last_err = Some(e.into()),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no download urls")))
}

/// Install PP-OCRv4 ONNX files (and optional platform ORT dynamic library) under `models_root/ocr/ppocr-v4-mobile/`.
/// Supports offline installation via `from: Some(dir)` containing `det.onnx`, `rec.onnx`, `keys.txt`
/// (and optionally `libonnxruntime.dylib` / `onnxruntime.dll`).
pub fn install(models_root: &Path, from: Option<&Path>) -> Result<()> {
    let ocr_root = models_root.join("ocr");
    fs::create_dir_all(&ocr_root)?;
    let lock = ocr_root.join(format!("{MODEL_ID}.install.partial"));
    fs::create_dir(&lock).map_err(|_| {
        Error::new(
            "ocr_install_busy",
            "已有 OCR 模型安装任务，或上次安装被强制终止",
        )
    })?;
    let result = install_locked(&ocr_root, from);
    let _ = fs::remove_dir_all(lock);
    result.map_err(|e| {
        if e.downcast_ref::<Error>().is_some() {
            e
        } else {
            let mut err = Error::new(
                "ocr_install_failed",
                "PaddleOCR 模型下载、读取或校验失败；可用 --from <本地目录> 离线安装",
            );
            err.hint = Some(format!(
                "离线目录需包含 det.onnx、rec.onnx、keys.txt，以及 {}（或设置 ORT_DYLIB_PATH）",
                ort_dylib_filename()
            ));
            err.into()
        }
    })
}

fn install_locked(ocr_root: &Path, from: Option<&Path>) -> Result<()> {
    let dir = ocr_root.join(MODEL_ID);
    fs::create_dir_all(&dir)?;

    let targets: [(&str, &[&str], u64); 3] = [
        ("det.onnx", &DET_URLS, MAX_MODEL_BYTES),
        ("rec.onnx", &REC_URLS, MAX_MODEL_BYTES),
        ("keys.txt", &KEYS_URLS, MAX_KEYS_BYTES),
    ];
    let mut staged: Vec<(&str, Cleanup)> = Vec::new();

    if let Some(source) = from {
        if !source.is_dir() {
            bail!("--from must be a directory containing det.onnx, rec.onnx, keys.txt");
        }
        for (name, _, max) in targets {
            let part = Cleanup(dir.join(format!("{name}.partial")));
            copy_checked(File::open(source.join(name))?, &part.0, max)?;
            staged.push((name, part));
        }
        let dylib = ort_dylib_filename();
        let src_dylib = source.join(dylib);
        if src_dylib.is_file() {
            let part = Cleanup(dir.join(format!("{dylib}.partial")));
            copy_checked(File::open(src_dylib)?, &part.0, MAX_DYLIB_BYTES)?;
            staged.push((dylib, part));
        }
    } else {
        for (name, urls, max) in targets {
            let part = Cleanup(dir.join(format!("{name}.partial")));
            download_any(urls, &part.0, max)?;
            staged.push((name, part));
        }
    }

    let mut files = std::collections::BTreeMap::new();
    for (name, part) in &staged {
        let len = fs::metadata(&part.0)?.len();
        let sha = sha256_file(&part.0)?;
        files.insert((*name).to_owned(), (len, sha));
    }

    for (name, part) in staged {
        crate::disk::replace_file(&part.0, &dir.join(name))?;
    }

    let manifest = Manifest {
        model_id: MODEL_ID.into(),
        files,
    };
    crate::disk::atomic_write(
        &dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_install_verifies_manifest_and_detects_tamper() {
        let f = crate::testutil::Fixture::new();
        let src = f.root.join("src");
        let models = f.root.join("models");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("det.onnx"), b"synthetic-det").unwrap();
        fs::write(src.join("rec.onnx"), b"synthetic-rec").unwrap();
        fs::write(src.join("keys.txt"), b"a\nb\nc\n").unwrap();
        fs::write(src.join(ort_dylib_filename()), b"synthetic-ort").unwrap();

        install(&models, Some(&src)).unwrap();
        let st = status(&models);
        assert_eq!(st["installed"], true);
        assert_eq!(st["verified"], true);

        // Tampering any model file fails verification.
        fs::write(model_dir(&models).join("rec.onnx"), b"tampered-rec").unwrap();
        assert_eq!(status(&models)["verified"], false);
    }

    #[test]
    fn invalid_offline_install_cleans_partials() {
        let f = crate::testutil::Fixture::new();
        let src = f.root.join("broken");
        let models = f.root.join("models");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("det.onnx"), b"ok").unwrap();
        let err = install(&models, Some(&src)).unwrap_err();
        assert_eq!(Error::from_anyhow(&err).code, "ocr_install_failed");
        let dir = model_dir(&models);
        if dir.exists() {
            assert!(fs::read_dir(&dir).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".partial")));
        }
    }
}
