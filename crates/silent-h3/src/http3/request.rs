use crate::decoder::Decoder;
use crate::encoder::Encoder;
use crate::field::Field;
use crate::http3::error::{Error, Result};
use crate::http3::frame::{Frame, FrameType};
use crate::http3::limits::Limits;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestEvent {
    Headers(Vec<Field>),
    Data(Vec<u8>),
    Trailers(Vec<Field>),
    Ignored { frame_type: u64 },
}

#[derive(Debug)]
pub struct RequestStream {
    stream_id: u64,
    limits: Limits,
    buffer: Vec<u8>,
    outbound: Vec<u8>,
    headers: Option<Vec<Field>>,
    trailers: Option<Vec<Field>>,
    body: Vec<u8>,
    sent_headers: bool,
    sent_trailers: bool,
    sent_body_len: usize,
    finished: bool,
}

impl RequestStream {
    pub fn new(stream_id: u64, limits: Limits) -> Self {
        Self {
            stream_id,
            limits,
            buffer: Vec::new(),
            outbound: Vec::new(),
            headers: None,
            trailers: None,
            body: Vec::new(),
            sent_headers: false,
            sent_trailers: false,
            sent_body_len: 0,
            finished: false,
        }
    }

    pub fn stream_id(&self) -> u64 {
        self.stream_id
    }

    pub fn headers(&self) -> Option<&[Field]> {
        self.headers.as_deref()
    }

    pub fn trailers(&self) -> Option<&[Field]> {
        self.trailers.as_deref()
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn pending_outbound_len(&self) -> usize {
        self.outbound.len()
    }

    pub fn take_outbound(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.outbound)
    }

    pub fn feed(&mut self, data: &[u8], decoder: &mut Decoder) -> Result<Vec<RequestEvent>> {
        if self.finished {
            return Err(Error::StreamFinished);
        }
        self.buffer.extend_from_slice(data);
        let mut events = Vec::new();
        loop {
            match Frame::decode(&self.buffer, self.limits.max_frame_size) {
                Ok((frame, consumed)) => {
                    let event = self.handle(frame, decoder)?;
                    self.buffer.drain(..consumed);
                    events.push(event);
                }
                Err(Error::Incomplete) => break,
                Err(error) => {
                    self.buffer.clear();
                    return Err(error);
                }
            }
        }
        Ok(events)
    }

    pub fn end_stream(&mut self) -> Result<()> {
        if self.finished {
            return Err(Error::StreamFinished);
        }
        if !self.buffer.is_empty() {
            return Err(Error::Incomplete);
        }
        if self.headers.is_none() {
            return Err(Error::MissingHeaders);
        }
        self.finished = true;
        Ok(())
    }

    pub fn send_frame(&mut self, frame: &Frame) -> Result<()> {
        frame.encode(&mut self.outbound)
    }

    pub fn send_headers(&mut self, encoder: &mut Encoder, fields: &[Field]) -> Result<()> {
        if self.sent_headers {
            return Err(if self.sent_trailers {
                Error::HeadersAfterTrailers
            } else {
                Error::DuplicateHeaders
            });
        }
        let block = encoder.encode_field_section(self.stream_id, fields)?;
        self.send_header_block(block)?;
        self.sent_headers = true;
        Ok(())
    }

    pub fn send_trailers(&mut self, encoder: &mut Encoder, fields: &[Field]) -> Result<()> {
        if !self.sent_headers {
            return Err(Error::MissingHeaders);
        }
        if self.sent_trailers {
            return Err(Error::HeadersAfterTrailers);
        }
        let block = encoder.encode_field_section(self.stream_id, fields)?;
        self.send_header_block(block)?;
        self.sent_trailers = true;
        Ok(())
    }

    pub fn send_data(&mut self, data: &[u8]) -> Result<()> {
        if !self.sent_headers {
            return Err(Error::MissingHeaders);
        }
        if self.sent_trailers {
            return Err(Error::DataAfterTrailers);
        }
        let total = self
            .sent_body_len
            .checked_add(data.len())
            .ok_or(Error::BodyTooLarge {
                limit: self.limits.max_request_body,
            })?;
        if total > self.limits.max_request_body {
            return Err(Error::BodyTooLarge {
                limit: self.limits.max_request_body,
            });
        }
        self.send_frame(&Frame::new(FrameType::Data, data))?;
        self.sent_body_len = total;
        Ok(())
    }

    fn send_header_block(&mut self, block: Vec<u8>) -> Result<()> {
        if block.len() > self.limits.max_header_block {
            return Err(Error::HeaderBlockTooLarge {
                size: block.len(),
                limit: self.limits.max_header_block,
            });
        }
        self.send_frame(&Frame::new(FrameType::Headers, block))
    }

    fn handle(&mut self, frame: Frame, decoder: &mut Decoder) -> Result<RequestEvent> {
        match frame.frame_type {
            FrameType::Headers => {
                if frame.payload.len() > self.limits.max_header_block {
                    return Err(Error::HeaderBlockTooLarge {
                        size: frame.payload.len(),
                        limit: self.limits.max_header_block,
                    });
                }
                let section = decoder.decode_field_section(self.stream_id, &frame.payload)?;
                if self.headers.is_none() {
                    self.headers = Some(section.fields.clone());
                    Ok(RequestEvent::Headers(section.fields))
                } else if self.trailers.is_none() {
                    self.trailers = Some(section.fields.clone());
                    Ok(RequestEvent::Trailers(section.fields))
                } else {
                    Err(Error::HeadersAfterTrailers)
                }
            }
            FrameType::Data => {
                if self.headers.is_none() {
                    return Err(Error::MissingHeaders);
                }
                if self.trailers.is_some() {
                    return Err(Error::DataAfterTrailers);
                }
                let total = self.body.len().checked_add(frame.payload.len()).ok_or(
                    Error::BodyTooLarge {
                        limit: self.limits.max_request_body,
                    },
                )?;
                if total > self.limits.max_request_body {
                    return Err(Error::BodyTooLarge {
                        limit: self.limits.max_request_body,
                    });
                }
                self.body.extend_from_slice(&frame.payload);
                Ok(RequestEvent::Data(frame.payload))
            }
            FrameType::PushPromise | FrameType::DuplicatePush => Err(Error::PushFrameUnexpected),
            FrameType::Unknown(code) => Ok(RequestEvent::Ignored { frame_type: code }),
            other => Err(Error::FrameUnexpected {
                frame_type: other.code(),
                stream_id: Some(self.stream_id),
            }),
        }
    }
}
