//! Moves an MP4's `moov` box in front of its media data ("fast start"), as
//! web players and Buzz's relay expect; xAI's videos end with it.

use std::path::Path;

/// A top-level box: its type and where it starts and ends in the file.
struct Span {
    kind: [u8; 4],
    start: usize,
    end: usize,
}

fn spans(bytes: &[u8]) -> Option<Vec<Span>> {
    let mut spans = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let size = u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize;
        let kind: [u8; 4] = bytes.get(at + 4..at + 8)?.try_into().ok()?;
        let len = match size {
            0 => bytes.len() - at,
            1 => u64::from_be_bytes(bytes.get(at + 8..at + 16)?.try_into().ok()?) as usize,
            n => n,
        };
        let end = at
            .checked_add(len)
            .filter(|&e| e <= bytes.len() && len >= 8)?;
        spans.push(Span {
            kind,
            start: at,
            end,
        });
        at = end;
    }
    Some(spans)
}

/// Adds `shift` to every chunk offset in `[from, to)` inside `moov`'s
/// `stco`/`co64` tables. False when a 32-bit offset would overflow.
fn shift_offsets(boxes: &mut [u8], from: u64, to: u64, shift: u64) -> bool {
    let mut at = 0;
    while at + 8 <= boxes.len() {
        let size = u32::from_be_bytes(boxes[at..at + 4].try_into().unwrap()) as usize;
        if size < 8 || at + size > boxes.len() {
            return true;
        }
        let kind: [u8; 4] = boxes[at + 4..at + 8].try_into().unwrap();
        let body = &mut boxes[at + 8..at + size];
        match &kind {
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => {
                if !shift_offsets(body, from, to, shift) {
                    return false;
                }
            }
            b"stco" | b"co64" if body.len() >= 8 => {
                let width = if &kind == b"stco" { 4 } else { 8 };
                let count = u32::from_be_bytes(body[4..8].try_into().unwrap()) as usize;
                for entry in body[8..].chunks_exact_mut(width).take(count) {
                    let offset = entry
                        .iter()
                        .fold(0u64, |value, &byte| (value << 8) | u64::from(byte));
                    if !(from..to).contains(&offset) {
                        continue;
                    }
                    let moved = offset + shift;
                    if width == 4 {
                        let Ok(moved) = u32::try_from(moved) else {
                            return false;
                        };
                        entry.copy_from_slice(&moved.to_be_bytes());
                    } else {
                        entry.copy_from_slice(&moved.to_be_bytes());
                    }
                }
            }
            _ => {}
        }
        at += size;
    }
    true
}

/// The file rewritten fast-start, or `None` when it already is or can't be.
fn rewrite(bytes: &[u8]) -> Option<Vec<u8>> {
    let spans = spans(bytes)?;
    let moov = spans.iter().position(|s| &s.kind == b"moov")?;
    let mdat = spans.iter().position(|s| &s.kind == b"mdat")?;
    if moov < mdat {
        return None;
    }
    let (moov_span, mdat_start) = (&spans[moov], spans[mdat].start);
    let mut moov_bytes = bytes[moov_span.start..moov_span.end].to_vec();
    let shift = moov_bytes.len() as u64;
    if !shift_offsets(
        &mut moov_bytes,
        mdat_start as u64,
        moov_span.start as u64,
        shift,
    ) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..mdat_start]);
    out.extend_from_slice(&moov_bytes);
    out.extend_from_slice(&bytes[mdat_start..moov_span.start]);
    out.extend_from_slice(&bytes[moov_span.end..]);
    Some(out)
}

/// Rewrites the file at `path` fast-start when it isn't; true if it did.
pub fn apply(path: &Path) -> std::io::Result<bool> {
    let bytes = std::fs::read(path)?;
    let Some(out) = rewrite(&bytes) else {
        return Ok(false);
    };
    let temp = path.with_extension("faststart.tmp");
    std::fs::write(&temp, &out)?;
    std::fs::rename(&temp, path)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn moov_moves_in_front_and_chunk_offsets_follow_the_data() {
        let ftyp = boxed(b"ftyp", b"isom\0\0\0\0");
        let mdat = boxed(b"mdat", b"FRAME-ONE");
        let payload_at = (ftyp.len() + 8) as u32;
        let mut stco_body = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stco_body.extend_from_slice(&payload_at.to_be_bytes());
        let stbl = boxed(b"stbl", &boxed(b"stco", &stco_body));
        let moov = boxed(
            b"moov",
            &boxed(b"trak", &boxed(b"mdia", &boxed(b"minf", &stbl))),
        );
        let file = [ftyp.clone(), mdat.clone(), moov.clone()].concat();

        let out = rewrite(&file).unwrap();
        let kinds: Vec<_> = spans(&out).unwrap().iter().map(|s| s.kind).collect();
        assert_eq!(kinds, [*b"ftyp", *b"moov", *b"mdat"]);
        let stco = out.windows(4).position(|w| w == b"stco").unwrap() + 4;
        let offset = u32::from_be_bytes(out[stco + 8..stco + 12].try_into().unwrap()) as usize;
        assert_eq!(&out[offset..offset + 9], b"FRAME-ONE");
        assert_eq!(rewrite(&out), None);
    }
}
