use crate::decoder::{Decoder, FieldSection};
use crate::encoder::Encoder;
use crate::field::Field;
use crate::http3::error::{Error, Result};
use crate::http3::frame::{Frame, FrameType};
use crate::http3::limits::Limits;

#[derive(Debug)]
pub struct QpackStreams {
    limits: Limits,
    encoder: Encoder,
    decoder: Decoder,
}

impl QpackStreams {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            encoder: Encoder::new(limits.max_qpack_table_capacity),
            decoder: Decoder::new(limits.max_qpack_table_capacity, limits.max_blocked_streams),
        }
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn encoder(&self) -> &Encoder {
        &self.encoder
    }

    pub fn encoder_mut(&mut self) -> &mut Encoder {
        &mut self.encoder
    }

    pub fn decoder(&self) -> &Decoder {
        &self.decoder
    }

    pub fn decoder_mut(&mut self) -> &mut Decoder {
        &mut self.decoder
    }

    pub fn feed_encoder_stream(&mut self, data: &[u8]) -> Result<usize> {
        Ok(self.decoder.feed_encoder_stream(data)?)
    }

    pub fn feed_decoder_stream(&mut self, data: &[u8]) -> Result<usize> {
        Ok(self.encoder.feed_decoder_stream(data)?)
    }

    pub fn take_encoder_stream(&mut self) -> Vec<u8> {
        self.encoder.take_encoder_stream()
    }

    pub fn take_decoder_stream(&mut self) -> Vec<u8> {
        self.decoder.take_decoder_stream()
    }

    pub fn pending_encoder_stream_len(&self) -> usize {
        self.encoder.pending_encoder_stream_len()
    }

    pub fn pending_decoder_stream_len(&self) -> usize {
        self.decoder.pending_decoder_stream_len()
    }

    pub fn blocked_streams(&self) -> usize {
        self.decoder.blocked_streams()
    }

    pub fn outstanding_sections(&self) -> usize {
        self.encoder.outstanding_sections()
    }

    pub fn set_capacity(&mut self, capacity: usize) -> Result<()> {
        Ok(self.encoder.set_capacity(capacity)?)
    }

    pub fn encode_field_section(&mut self, stream_id: u64, fields: &[Field]) -> Result<Vec<u8>> {
        Ok(self.encoder.encode_field_section(stream_id, fields)?)
    }

    pub fn decode_field_section(&mut self, stream_id: u64, encoded: &[u8]) -> Result<FieldSection> {
        Ok(self.decoder.decode_field_section(stream_id, encoded)?)
    }

    pub fn encode_headers_frame(&mut self, stream_id: u64, fields: &[Field]) -> Result<Frame> {
        let block = self.encode_field_section(stream_id, fields)?;
        if block.len() > self.limits.max_header_block {
            return Err(Error::HeaderBlockTooLarge {
                size: block.len(),
                limit: self.limits.max_header_block,
            });
        }
        Ok(Frame::new(FrameType::Headers, block))
    }

    pub fn decode_headers_frame(&mut self, stream_id: u64, frame: &Frame) -> Result<FieldSection> {
        if frame.frame_type != FrameType::Headers {
            return Err(Error::FrameUnexpected {
                frame_type: frame.frame_type.code(),
                stream_id: Some(stream_id),
            });
        }
        if frame.payload.len() > self.limits.max_header_block {
            return Err(Error::HeaderBlockTooLarge {
                size: frame.payload.len(),
                limit: self.limits.max_header_block,
            });
        }
        self.decode_field_section(stream_id, &frame.payload)
    }
}
