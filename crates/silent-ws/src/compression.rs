use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

use crate::error::{ProtocolError, WsError};

const DEFLATE_TAIL: [u8; 4] = [0x00, 0x00, 0xff, 0xff];
const OUTPUT_CHUNK: usize = 8 * 1024;

#[derive(Debug)]
pub(crate) struct Deflater {
    window_bits: u8,
    context_takeover: bool,
    state: Option<Compress>,
}

impl Deflater {
    pub(crate) const fn new(window_bits: u8, context_takeover: bool) -> Self {
        Self {
            window_bits,
            context_takeover,
            state: None,
        }
    }

    pub(crate) fn compress(&mut self, input: &[u8]) -> Result<Vec<u8>, WsError> {
        let mut state = self.take_state();
        let mut output = Vec::with_capacity(input.len() / 2 + 16);
        let mut offset = 0usize;
        let mut idle = 0usize;

        loop {
            let mut chunk = [0u8; OUTPUT_CHUNK];
            let before_in = state.total_in();
            let before_out = state.total_out();
            let source = input.get(offset..).unwrap_or_default();
            let status = state
                .compress(source, &mut chunk, FlushCompress::Sync)
                .map_err(|_| compression_error())?;

            let consumed = usize::try_from(state.total_in().saturating_sub(before_in))
                .map_err(|_| compression_error())?;
            let produced = usize::try_from(state.total_out().saturating_sub(before_out))
                .map_err(|_| compression_error())?;
            offset = offset.saturating_add(consumed);
            output.extend_from_slice(chunk.get(..produced).unwrap_or_default());

            if offset >= input.len() && produced == 0 {
                break;
            }
            if consumed == 0 && produced == 0 {
                idle += 1;
                if idle > 1 {
                    return Err(compression_error());
                }
            } else {
                idle = 0;
            }
            if matches!(status, Status::StreamEnd) {
                break;
            }
        }

        self.store_state(state);
        if output.ends_with(&DEFLATE_TAIL) {
            output.truncate(output.len().saturating_sub(DEFLATE_TAIL.len()));
        }
        Ok(output)
    }

    fn take_state(&mut self) -> Compress {
        if self.context_takeover {
            self.state.take().unwrap_or_else(|| {
                Compress::new_with_window_bits(
                    Compression::default(),
                    false,
                    backend_window_bits(self.window_bits),
                )
            })
        } else {
            Compress::new_with_window_bits(
                Compression::default(),
                false,
                backend_window_bits(self.window_bits),
            )
        }
    }

    fn store_state(&mut self, state: Compress) {
        if self.context_takeover {
            self.state = Some(state);
        }
    }
}

#[derive(Debug)]
pub(crate) struct Inflater {
    window_bits: u8,
    context_takeover: bool,
    state: Option<Decompress>,
}

impl Inflater {
    pub(crate) const fn new(window_bits: u8, context_takeover: bool) -> Self {
        Self {
            window_bits,
            context_takeover,
            state: None,
        }
    }

    pub(crate) fn decompress(&mut self, input: &[u8], limit: usize) -> Result<Vec<u8>, WsError> {
        let mut state = self.take_state();
        let mut source = Vec::with_capacity(input.len().saturating_add(DEFLATE_TAIL.len()));
        source.extend_from_slice(input);
        source.extend_from_slice(&DEFLATE_TAIL);

        let mut output = Vec::new();
        let mut offset = 0usize;
        let mut idle = 0usize;

        loop {
            let mut chunk = [0u8; OUTPUT_CHUNK];
            let before_in = state.total_in();
            let before_out = state.total_out();
            let data = source.get(offset..).unwrap_or_default();
            let status = state
                .decompress(data, &mut chunk, FlushDecompress::Sync)
                .map_err(|_| invalid_compressed())?;

            let consumed = usize::try_from(state.total_in().saturating_sub(before_in))
                .map_err(|_| invalid_compressed())?;
            let produced = usize::try_from(state.total_out().saturating_sub(before_out))
                .map_err(|_| invalid_compressed())?;
            offset = offset.saturating_add(consumed);

            if produced > 0 {
                let total = output.len().saturating_add(produced);
                if total > limit {
                    return Err(WsError::MessageTooLarge { limit });
                }
                output.extend_from_slice(chunk.get(..produced).unwrap_or_default());
            }

            if offset >= source.len() && produced == 0 {
                break;
            }
            if consumed == 0 && produced == 0 {
                idle += 1;
                if idle > 1 {
                    return Err(invalid_compressed());
                }
            } else {
                idle = 0;
            }
            if matches!(status, Status::StreamEnd) {
                break;
            }
        }

        self.store_state(state);
        Ok(output)
    }

    fn take_state(&mut self) -> Decompress {
        if self.context_takeover {
            self.state.take().unwrap_or_else(|| {
                Decompress::new_with_window_bits(false, backend_window_bits(self.window_bits))
            })
        } else {
            Decompress::new_with_window_bits(false, backend_window_bits(self.window_bits))
        }
    }

    fn store_state(&mut self, state: Decompress) {
        if self.context_takeover {
            self.state = Some(state);
        }
    }
}

const fn backend_window_bits(window_bits: u8) -> u8 {
    if window_bits < 9 {
        9
    } else {
        window_bits
    }
}

fn compression_error() -> WsError {
    WsError::Protocol(ProtocolError::CompressionFailed)
}

fn invalid_compressed() -> WsError {
    WsError::Protocol(ProtocolError::InvalidCompressedData)
}
