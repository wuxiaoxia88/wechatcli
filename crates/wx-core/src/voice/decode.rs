use crate::Error;
use anyhow::Result;

pub struct Audio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub duration_ms: i64,
}

pub(super) fn header_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x02#!SILK_V3") {
        "tencent"
    } else if bytes.starts_with(b"#!SILK_V3") {
        "standard"
    } else {
        container_kind(bytes)
    }
}

pub(super) const MAX_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn decode_failure(length: usize, bytes: &[u8]) -> Error {
    let mut e = Error::new("voice_decode_failed", "SILK 数据无效或解码失败");
    e.details = serde_json::json!({"byte_length":length,"header_type":header_type(bytes)});
    e
}

pub(super) fn valid_framing(bytes: &[u8]) -> bool {
    if !matches!(header_type(bytes), "tencent" | "standard") || bytes.len() > MAX_BYTES {
        return false;
    }
    let standard = bytes.strip_prefix(&[2]).unwrap_or(bytes);
    // Validate framing before allocating decoded output. Each packet can contain up to 100ms.
    let mut packets = &standard[b"#!SILK_V3".len()..];
    let mut count = 0;
    while !packets.is_empty() {
        if packets.len() < 2 {
            return false;
        }
        let size = i16::from_le_bytes([packets[0], packets[1]]);
        packets = &packets[2..];
        if size == -1 {
            if !packets.is_empty() {
                return false;
            }
            break;
        }
        if size <= 0 || size as usize > 1024 || packets.len() < size as usize {
            return false;
        }
        count += 1;
        if count > 6000 {
            return false;
        }
        packets = &packets[size as usize..];
    }
    count > 0
}

pub fn decode(bytes: &[u8]) -> Result<Audio> {
    let failure = || decode_failure(bytes.len(), bytes);
    if !valid_framing(bytes) {
        return Err(failure().into());
    }
    let standard = bytes.strip_prefix(&[2]).unwrap_or(bytes);
    let pcm = silk_codec::DecoderBuilder::default()
        .output_sample_rate(24000)
        .build()
        .and_then(|mut d| d.decode(standard))
        .map_err(|_| failure())?;
    if pcm.is_empty() || pcm.len() > 24000 * 120 {
        return Err(failure().into());
    }
    let duration_ms = pcm.len() as i64 * 1000 / 24000;
    // Sherpa's band-limited resampler works entirely on slices, with anti-alias filtering.
    let input: Vec<f32> = pcm.into_iter().map(|s| s as f32 / 32768.0).collect();
    let resampler = sherpa_onnx::LinearResampler::create(24000, 16000).ok_or_else(failure)?;
    let samples = resampler.resample(&input, true);
    Ok(Audio {
        samples,
        sample_rate: 16000,
        duration_ms,
    })
}

/// Names a non-SILK container by its magic bytes only, for diagnostics.
fn container_kind(bytes: &[u8]) -> &'static str {
    let at = |offset: usize, magic: &[u8]| bytes.get(offset..offset + magic.len()) == Some(magic);
    if at(0, b"#!AMR-WB") {
        "amr_wb"
    } else if at(0, b"#!AMR") {
        "amr"
    } else if at(0, b"OggS") {
        "ogg"
    } else if at(4, b"ftyp") {
        "mp4"
    } else if at(0, b"ID3") || at(0, &[0xff, 0xfb]) || at(0, &[0xff, 0xf3]) {
        "mp3"
    } else if at(0, &[0xff, 0xf1]) || at(0, &[0xff, 0xf9]) {
        "aac_adts"
    } else if at(0, b"RIFF") {
        "riff"
    } else if at(0, b"fLaC") {
        "flac"
    } else if at(0, &[0x28, 0xb5, 0x2f, 0xfd]) {
        "zstd"
    } else if at(0, &[0x1f, 0x8b]) {
        "gzip"
    } else if at(0, b"wxgf") {
        "wxgf"
    } else if at(0, &[0x02]) {
        "prefix02_other"
    } else {
        "unknown"
    }
}

#[cfg(test)]
pub(crate) fn fixture() -> Vec<u8> {
    let samples: Vec<i16> = (0..24000)
        .map(|i| ((i as f32 * 440.0 * std::f32::consts::TAU / 24000.0).sin() * 5000.0) as i16)
        .collect();
    silk_codec::EncoderBuilder::default()
        .build()
        .unwrap()
        .encode(&samples, false)
        .unwrap()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthesized_roundtrip_and_malformed_inputs() {
        let standard = fixture();
        for bytes in [standard.clone(), [vec![2], standard.clone()].concat()] {
            let audio = decode(&bytes).unwrap();
            assert!((980..=1020).contains(&audio.duration_ms));
            assert!((15600..=16400).contains(&audio.samples.len()));
        }
        for n in 0..standard.len().min(100) {
            let _ = decode(&standard[..n]);
        }
        let mut seed = 7u64;
        for n in 0..300 {
            let mut bytes = b"\x02#!SILK_V3".to_vec();
            for _ in 0..n {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                bytes.push((seed >> 32) as u8);
            }
            let _ = decode(&bytes);
        }
        let error = Error::from_anyhow(&decode(b"bad").err().unwrap());
        assert_eq!(error.code, "voice_decode_failed");
        assert_eq!(
            error.details,
            serde_json::json!({"header_type":"unknown","byte_length":3})
        );
    }
}
