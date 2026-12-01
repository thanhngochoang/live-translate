//! Minimal reader for SentencePiece `.model` files (protobuf `ModelProto`).
//!
//! Only field 1 (repeated `SentencePiece`: 1 = piece string, 2 = float score)
//! is read; everything else is skipped by wire type.

use std::collections::HashMap;

use crate::error::CoreError;

#[derive(Debug, Clone)]
pub struct SentencePieceModel {
    pub pieces: Vec<String>,
    pub scores: Vec<f32>,
    pub piece_to_index: HashMap<String, usize>,
}

fn bad(msg: &str) -> CoreError {
    CoreError::ModelFiles(format!("sentencepiece model: {msg}"))
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn varint(&mut self) -> Result<u64, CoreError> {
        let mut result = 0u64;
        let mut shift = 0u32;
        loop {
            let b = *self.buf.get(self.pos).ok_or_else(|| bad("truncated varint"))?;
            self.pos += 1;
            if shift < 64 {
                result |= u64::from(b & 0x7F) << shift;
            }
            if b & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
        }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], CoreError> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.buf.len()).ok_or_else(|| bad("truncated field"))?;
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn skip(&mut self, wire: u64) -> Result<(), CoreError> {
        match wire {
            0 => {
                self.varint()?;
            }
            1 => {
                self.take(8)?;
            }
            2 => {
                let n = self.varint()? as usize;
                self.take(n)?;
            }
            5 => {
                self.take(4)?;
            }
            w => return Err(bad(&format!("unsupported wire type {w}"))),
        }
        Ok(())
    }
}

impl SentencePieceModel {
    pub fn load(bytes: &[u8]) -> Result<Self, CoreError> {
        let mut r = Reader { buf: bytes, pos: 0 };
        let mut pieces = Vec::new();
        let mut scores = Vec::new();
        while r.pos < bytes.len() {
            let tag = r.varint()?;
            if tag >> 3 == 1 && tag & 7 == 2 {
                let len = r.varint()? as usize;
                let mut sub = Reader { buf: r.take(len)?, pos: 0 };
                let mut piece = String::new();
                let mut score = 0.0f32;
                while sub.pos < sub.buf.len() {
                    let t = sub.varint()?;
                    match (t >> 3, t & 7) {
                        (1, 2) => {
                            let n = sub.varint()? as usize;
                            piece = String::from_utf8_lossy(sub.take(n)?).into_owned();
                        }
                        (2, 5) => {
                            let b = sub.take(4)?;
                            score = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                        }
                        (_, w) => sub.skip(w)?,
                    }
                }
                pieces.push(piece);
                scores.push(score);
            } else {
                r.skip(tag & 7)?;
            }
        }
        let piece_to_index = pieces.iter().enumerate().map(|(i, p)| (p.clone(), i)).collect();
        Ok(Self { pieces, scores, piece_to_index })
    }
}
