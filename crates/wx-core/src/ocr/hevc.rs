//! Extract the first random-access picture from a wxgf or Annex-B HEVC stream.
use crate::Error;

pub(super) fn is_hevc(bytes: &[u8]) -> bool {
    bytes.starts_with(b"wxgf") || bytes.starts_with(&[0, 0, 1]) || bytes.starts_with(&[0, 0, 0, 1])
}

fn start_code(bytes: &[u8]) -> Option<(usize, usize)> {
    let i = bytes.windows(3).position(|b| b == [0, 0, 1])?;
    if i > 0 && bytes[i - 1] == 0 {
        Some((i - 1, 4))
    } else {
        Some((i, 3))
    }
}

fn nal_type(nal: &[u8]) -> Option<u8> {
    (nal.len() >= 3 && nal[0] & 0x80 == 0 && nal[1] & 7 != 0).then(|| (nal[0] >> 1) & 63)
}

/// Prefer the primary image partition, which is typically larger than its mask
/// or preview. Try the bare stream layout when no self-contained partition exists.
fn wxgf_picture(bytes: &[u8]) -> Option<Picture<'_>> {
    let header_len = usize::from(*bytes.get(4)?).max(5);
    let mut rest = bytes.get(header_len..)?;
    let mut best = None;
    let mut best_len = 0;
    while let Some((index, prefix)) = start_code(rest) {
        let absolute = bytes.len() - rest.len() + index;
        let partition = [absolute, absolute + usize::from(prefix == 4)]
            .into_iter()
            .find_map(|start| {
                let length =
                    u32::from_be_bytes(bytes.get(start.checked_sub(4)?..start)?.try_into().ok()?)
                        as usize;
                (length >= 7).then_some(())?;
                let end = start.checked_add(length)?;
                Some((end, bytes.get(start..end)?))
            });
        if let Some((end, partition)) = partition {
            if partition.len() > best_len {
                if let Some(picture) = annex_b_picture(partition) {
                    best_len = partition.len();
                    best = Some(picture);
                }
            }
            rest = &bytes[end..];
        } else {
            rest = &rest[index + prefix..];
        }
    }
    best.or_else(|| annex_b_picture(&bytes[header_len..]))
}

pub(super) struct Picture<'a> {
    pub parameters: [&'a [u8]; 3],
    pub slices: Vec<&'a [u8]>,
}

impl Picture<'_> {
    #[cfg(target_os = "macos")]
    pub fn length_prefixed(&self) -> Vec<u8> {
        let mut sample = Vec::new();
        for nal in &self.slices {
            sample.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            sample.extend_from_slice(nal);
        }
        sample
    }

    #[cfg(windows)]
    pub fn annex_b(&self) -> Vec<u8> {
        let mut stream = Vec::new();
        for nal in self.parameters.iter().chain(&self.slices) {
            stream.extend_from_slice(&[0, 0, 0, 1]);
            stream.extend_from_slice(nal);
        }
        stream
    }
}

pub(super) fn first_picture(bytes: &[u8]) -> Result<Picture<'_>, Error> {
    let invalid = || Error::new("ocr_invalid_image", "wxgf / HEVC 码流无有效首帧");
    if bytes.len() > super::MAX_IMAGE_BYTES {
        return Err(invalid());
    }
    if bytes.starts_with(b"wxgf") {
        wxgf_picture(bytes)
    } else {
        annex_b_picture(bytes)
    }
    .ok_or_else(invalid)
}

fn annex_b_picture(mut stream: &[u8]) -> Option<Picture<'_>> {
    let mut parameters: [&[u8]; 3] = [&[]; 3];
    let mut slices = Vec::new();
    while let Some((offset, prefix)) = start_code(stream) {
        let data = &stream[offset + prefix..];
        let end = start_code(data).map_or(data.len(), |(next, _)| next);
        let nal = &data[..end];
        stream = &data[end..];
        match nal_type(nal) {
            Some(kind @ 32..=34) if slices.is_empty() => parameters[(kind - 32) as usize] = nal,
            Some(kind @ 0..=31) => {
                let first_slice = nal[2] & 0x80 != 0;
                if first_slice && !slices.is_empty() {
                    break;
                }
                if !slices.is_empty() || (first_slice && (16..=23).contains(&kind)) {
                    if slices.len() == 4096 {
                        return None;
                    }
                    slices.push(nal);
                }
            }
            Some(32..=37) if !slices.is_empty() => break,
            _ => {}
        }
    }
    if parameters.iter().any(|nal| nal.is_empty()) || slices.is_empty() {
        return None;
    }
    Some(Picture { parameters, slices })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_synthetic_encoded_fixture() {
        let fixture = include_bytes!("../../tests/fixtures/m11.wxgf");
        assert!(fixture.len() < 50_000);
        let picture = first_picture(fixture).unwrap();
        assert_eq!(
            picture.parameters.map(nal_type),
            [Some(32), Some(33), Some(34)]
        );
        let first = picture.slices[0];
        assert!(nal_type(first).is_some_and(|kind| (16..=23).contains(&kind)));
        #[cfg(target_os = "macos")]
        assert_eq!(
            &picture.length_prefixed()[..4],
            &(first.len() as u32).to_be_bytes()
        );
        #[cfg(windows)]
        assert!(picture.annex_b().starts_with(&[0, 0, 0, 1, 64]));
    }

    #[test]
    fn selects_first_picture_of_largest_valid_partition() {
        let preview: Vec<_> = [64, 66, 68, 40]
            .into_iter()
            .flat_map(|n| [0, 0, 0, 1, n, 1, 128])
            .collect();
        let payload: Vec<_> = [64, 66, 68, 38, 38]
            .into_iter()
            .flat_map(|n| [0, 0, 0, 1, n, 1, 128])
            .collect();
        let mut wrapped = b"wxgf\x12synthetic1234".to_vec();
        for partition in [preview, payload] {
            wrapped.extend_from_slice(&(partition.len() as u32).to_be_bytes());
            wrapped.extend_from_slice(&partition);
            wrapped.extend_from_slice(b"unrelated trailer");
        }
        let picture = first_picture(&wrapped).unwrap();
        assert_eq!(
            picture.parameters,
            [&[64, 1, 128], &[66, 1, 128], &[68, 1, 128]]
        );
        assert_eq!(picture.slices, [&[38, 1, 128]]);
        assert!(first_picture(b"wxgf\0\0\x01\x26").is_err());
    }
}
