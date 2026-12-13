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
    let mut e = Error::new("voice_decode_failed", "语音数据无效或解码失败");
    e.details = serde_json::json!({"byte_length":length,"header_type":header_type(bytes)});
    e
}

pub(super) fn valid_framing(bytes: &[u8]) -> bool {
    if bytes.starts_with(OPUS_MAGIC) {
        return opus_stream(bytes).is_some();
    }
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
        if count > MAX_PACKETS {
            return false;
        }
        packets = &packets[size as usize..];
    }
    count > 0
}

const OPUS_MAGIC: &[u8] = b"#!OPUS_RAW_V1";
const MAX_PACKETS: usize = 6000;
const RATE: opus1::SampleRate = opus1::SampleRate::Hz16000;

struct OpusStream<'a> {
    channels: opus1::Channels,
    packets: Vec<&'a [u8]>,
    samples: usize,
}

fn opus_stream(bytes: &[u8]) -> Option<OpusStream<'_>> {
    use opus1::{packet, Channels};
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let (header, mut data) = bytes.strip_prefix(OPUS_MAGIC)?.split_at_checked(3)?;
    // Only the middle byte appears to indicate channels. The outer bytes
    // (observed 02 and 00) are undocumented. Fall back to the packet TOC
    // for unknown counts; a single Opus stream carries at most two channels.
    let mut packets = Vec::new();
    let mut samples = 0;
    while !data.is_empty() {
        let (size, rest) = data.split_at_checked(2)?;
        let len = u16::from_le_bytes([size[0], size[1]]) as usize;
        if len == 0 || packets.len() >= MAX_PACKETS {
            return None;
        }
        let (payload, tail) = rest.split_at_checked(len)?;
        let parsed = packet::parse(payload, packet::Framing::Normal).ok()?;
        samples += parsed.nb_frames() * packet::samples_per_frame(parsed.toc(), RATE);
        if samples > 16000 * 120 {
            return None;
        }
        packets.push(payload);
        data = tail;
    }
    let first = packets.first()?;
    let channels = match header[1] {
        1 => Channels::Mono,
        2 => Channels::Stereo,
        _ => packet::nb_channels(first[0]),
    };
    Some(OpusStream {
        channels,
        packets,
        samples,
    })
}

fn decode_opus(stream: OpusStream<'_>) -> Option<Audio> {
    let mut decoder = opus1::OpusDecoder::new(RATE, stream.channels).ok()?;
    let channels = stream.channels as usize;
    // Opus packets contain at most 120 ms per channel.
    let mut pcm = vec![0.0; 1920 * channels];
    let mut samples = Vec::with_capacity(stream.samples);
    for packet in stream.packets {
        let count = decoder.decode(packet, 1920, &mut pcm).ok()?;
        if count == 0 || samples.len() + count > stream.samples {
            return None;
        }
        samples.extend(
            pcm[..count * channels]
                .chunks_exact(channels)
                .map(|frame| frame.iter().sum::<f32>() / channels as f32),
        );
    }
    (samples.len() == stream.samples).then_some(Audio {
        duration_ms: samples.len() as i64 * 1000 / 16000,
        sample_rate: 16000,
        samples,
    })
}

pub fn decode(bytes: &[u8]) -> Result<Audio> {
    let failure = || decode_failure(bytes.len(), bytes);
    if bytes.starts_with(OPUS_MAGIC) {
        return opus_stream(bytes)
            .and_then(decode_opus)
            .ok_or_else(|| failure().into());
    }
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
    if at(0, OPUS_MAGIC) {
        "opus_raw"
    } else if at(0, b"#!AMR-WB") {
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
    fn opus_fixture(channels: opus1::Channels, bandwidth: opus1::Bandwidth) -> Vec<u8> {
        let mut encoder = opus1::OpusEncoder::new(
            opus1::SampleRate::Hz48000,
            channels,
            opus1::Application::RestrictedLowDelay,
        )
        .unwrap();
        encoder.set_bandwidth(Some(bandwidth));
        let mut bytes = OPUS_MAGIC.to_vec();
        bytes.extend([2, channels as u8, 0]);
        let mut packet = [0; 1500];
        for i in 0..50 {
            let mut input = Vec::new();
            for n in i * 960..(i + 1) * 960 {
                let tone = (n as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin() * 0.5;
                input.push(tone);
                if channels == opus1::Channels::Stereo {
                    input.push(0.0);
                }
            }
            let len = encoder.encode(&input, 960, &mut packet).unwrap();
            assert_eq!(opus1::packet::bandwidth(packet[0]), bandwidth);
            bytes.extend((len as u16).to_le_bytes());
            bytes.extend(&packet[..len]);
        }
        bytes
    }

    #[test]
    fn opus_celt_roundtrip() {
        use opus1::{Bandwidth, Channels};
        for (channels, bandwidth, toc) in [
            (Channels::Mono, Bandwidth::Wideband, 0xb8),
            (Channels::Mono, Bandwidth::Fullband, 0xf8),
            (Channels::Stereo, Bandwidth::Fullband, 0xfc),
        ] {
            let bytes = opus_fixture(channels, bandwidth);
            assert_eq!(bytes[18], toc);
            let audio = decode(&bytes).unwrap();
            assert_eq!(audio.sample_rate, 16000);
            assert!((audio.duration_ms - 1000).abs() <= 40);
            assert_eq!(audio.samples.len(), 16000);
            let rms = (audio.samples.iter().map(|x| x * x).sum::<f32>() / 16000.0).sqrt();
            assert!((0.25..0.45).contains(&(rms * channels as usize as f32)));
        }
    }

    #[test]
    fn malformed_opus_is_classified() {
        let header = b"#!OPUS_RAW_V1\x02\x01\x00";
        for bytes in [
            OPUS_MAGIC.to_vec(),
            header.to_vec(),
            [header.as_slice(), &[1]].concat(),
            [header.as_slice(), &[0, 0]].concat(),
            [header.as_slice(), &[255, 255, 0xb8]].concat(),
            [header.as_slice(), &[1, 0, 0xbb]].concat(),
            [header.as_slice(), &[1, 0, 0x80].repeat(MAX_PACKETS + 1)].concat(),
            [header.as_slice(), &[1, 0, 0x18].repeat(2001)].concat(),
            [header.as_slice(), &vec![0; MAX_BYTES]].concat(),
        ] {
            let error = Error::from_anyhow(&decode(&bytes).err().unwrap());
            assert_eq!(error.code, "voice_decode_failed");
            assert_eq!(
                error.details,
                serde_json::json!({"header_type":"opus_raw","byte_length":bytes.len()})
            );
        }
    }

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
