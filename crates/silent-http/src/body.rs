use bytes::{Buf, Bytes, BytesMut};

use crate::error::HttpError;
use crate::headers::{parse_header_lines, FieldMode, Headers};
use crate::limits::Limits;
use crate::util::{find_seq, parse_hex_u64, split_crlf_lines, CRLF, CRLFCRLF};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyKind {
    None,
    Fixed(u64),
    Chunked,
}

#[derive(Debug, Default)]
pub struct BodyEvent {
    pub data: Option<Bytes>,
    pub trailers: Option<Headers>,
    pub finished: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkPhase {
    Size { scan: usize },
    Data,
    DataCrlf,
    Trailers { scan: usize },
    Complete,
}

#[derive(Debug)]
pub struct BodyDecoder {
    kind: BodyKind,
    limits: Limits,
    remaining: u64,
    received: u64,
    phase: ChunkPhase,
    finished: bool,
}

impl BodyDecoder {
    pub fn new(kind: BodyKind, limits: &Limits) -> Self {
        let remaining = match kind {
            BodyKind::Fixed(length) => length,
            _ => 0,
        };
        Self {
            kind,
            limits: *limits,
            remaining,
            received: 0,
            phase: ChunkPhase::Size { scan: 0 },
            finished: false,
        }
    }

    pub fn kind(&self) -> BodyKind {
        self.kind
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn received(&self) -> u64 {
        self.received
    }

    pub fn remaining(&self) -> Option<u64> {
        match self.kind {
            BodyKind::Fixed(_) => Some(self.remaining),
            _ => None,
        }
    }

    pub fn decode(&mut self, buffer: &mut BytesMut) -> Result<BodyEvent, HttpError> {
        if self.finished {
            return Ok(BodyEvent {
                finished: true,
                ..BodyEvent::default()
            });
        }
        match self.kind {
            BodyKind::None => {
                self.finished = true;
                Ok(BodyEvent {
                    finished: true,
                    ..BodyEvent::default()
                })
            }
            BodyKind::Fixed(length) => self.decode_fixed(buffer, length),
            BodyKind::Chunked => self.decode_chunked(buffer),
        }
    }

    fn decode_fixed(&mut self, buffer: &mut BytesMut, length: u64) -> Result<BodyEvent, HttpError> {
        if length > self.limits.max_body_bytes {
            return Err(HttpError::BodyTooLarge);
        }
        if self.remaining == 0 {
            self.finished = true;
            return Ok(BodyEvent {
                finished: true,
                ..BodyEvent::default()
            });
        }
        if buffer.is_empty() {
            return Ok(BodyEvent::default());
        }
        let take = self.remaining.min(buffer.len() as u64) as usize;
        let data = buffer.split_to(take).freeze();
        self.remaining -= take as u64;
        self.received += take as u64;
        let finished = self.remaining == 0;
        self.finished = finished;
        Ok(BodyEvent {
            data: Some(data),
            trailers: None,
            finished,
        })
    }

    fn decode_chunked(&mut self, buffer: &mut BytesMut) -> Result<BodyEvent, HttpError> {
        loop {
            match self.phase {
                ChunkPhase::Size { scan } => match find_seq(buffer, CRLF, scan) {
                    Some(position) => {
                        if position > self.limits.max_chunk_line {
                            return Err(HttpError::ChunkLineTooLong);
                        }
                        let size = parse_chunk_size(&buffer[..position])?;
                        buffer.advance(position + CRLF.len());
                        if size == 0 {
                            self.phase = ChunkPhase::Trailers { scan: 0 };
                            continue;
                        }
                        if size > self.limits.max_chunk_bytes {
                            return Err(HttpError::ChunkTooLarge);
                        }
                        if self.received.saturating_add(size) > self.limits.max_body_bytes {
                            return Err(HttpError::BodyTooLarge);
                        }
                        self.remaining = size;
                        self.phase = ChunkPhase::Data;
                    }
                    None => {
                        if buffer.len() > self.limits.max_chunk_line {
                            return Err(HttpError::ChunkLineTooLong);
                        }
                        self.phase = ChunkPhase::Size {
                            scan: buffer.len().saturating_sub(1),
                        };
                        return Ok(BodyEvent::default());
                    }
                },
                ChunkPhase::Data => {
                    if buffer.is_empty() {
                        return Ok(BodyEvent::default());
                    }
                    let take = self.remaining.min(buffer.len() as u64) as usize;
                    let data = buffer.split_to(take).freeze();
                    self.remaining -= take as u64;
                    self.received += take as u64;
                    if self.remaining == 0 {
                        self.phase = ChunkPhase::DataCrlf;
                    }
                    return Ok(BodyEvent {
                        data: Some(data),
                        trailers: None,
                        finished: false,
                    });
                }
                ChunkPhase::DataCrlf => {
                    if buffer.len() < CRLF.len() {
                        return Ok(BodyEvent::default());
                    }
                    if !buffer.starts_with(CRLF) {
                        return Err(HttpError::MalformedChunk);
                    }
                    buffer.advance(CRLF.len());
                    self.phase = ChunkPhase::Size { scan: 0 };
                }
                ChunkPhase::Trailers { scan } => {
                    if buffer.starts_with(CRLF) {
                        buffer.advance(CRLF.len());
                        return Ok(self.finish_with_trailers(Headers::new()));
                    }
                    match find_seq(buffer, CRLFCRLF, scan) {
                        Some(position) => {
                            let block = buffer.split_to(position + CRLFCRLF.len());
                            let lines = split_crlf_lines(&block[..position])?;
                            let trailers =
                                parse_header_lines(&lines, &self.limits, FieldMode::Trailer)?;
                            return Ok(self.finish_with_trailers(trailers));
                        }
                        None => {
                            if buffer.len() > self.limits.max_trailer_bytes {
                                return Err(HttpError::TrailersTooLarge);
                            }
                            self.phase = ChunkPhase::Trailers {
                                scan: buffer.len().saturating_sub(CRLFCRLF.len() - 1),
                            };
                            return Ok(BodyEvent::default());
                        }
                    }
                }
                ChunkPhase::Complete => {
                    return Ok(BodyEvent {
                        finished: true,
                        ..BodyEvent::default()
                    });
                }
            }
        }
    }

    fn finish_with_trailers(&mut self, trailers: Headers) -> BodyEvent {
        self.phase = ChunkPhase::Complete;
        self.finished = true;
        BodyEvent {
            data: None,
            trailers: Some(trailers),
            finished: true,
        }
    }
}

fn parse_chunk_size(line: &[u8]) -> Result<u64, HttpError> {
    let size_part = match line.iter().position(|&byte| byte == b';') {
        Some(position) => &line[..position],
        None => line,
    };
    parse_hex_u64(size_part).ok_or(HttpError::InvalidChunkSize)
}
