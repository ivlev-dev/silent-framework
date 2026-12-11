use std::collections::BTreeMap;

use crate::field::Field;
use crate::http3::control::{ControlEvent, ControlStream};
use crate::http3::error::{Error, Result};
use crate::http3::limits::Limits;
use crate::http3::qpack::QpackStreams;
use crate::http3::request::{RequestEvent, RequestStream};
use crate::http3::settings::Settings;
use crate::http3::uni::{decode_stream_type, UniStreamType};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Http3Event {
    Settings(Settings),
    GoAway(u64),
    MaxPushId(u64),
    CancelPush(u64),
    Headers { stream_id: u64, fields: Vec<Field> },
    Data { stream_id: u64, data: Vec<u8> },
    Trailers { stream_id: u64, fields: Vec<Field> },
    StreamEnded { stream_id: u64 },
    IgnoredFrame { stream_id: u64, frame_type: u64 },
}

#[derive(Debug)]
enum UniStreamState {
    Type(Vec<u8>),
    Control(Box<ControlStream>),
    QpackEncoder,
    QpackDecoder,
    Ignored,
}

#[derive(Debug)]
pub struct Connection {
    limits: Limits,
    qpack: QpackStreams,
    control_stream_id: Option<u64>,
    encoder_stream_id: Option<u64>,
    decoder_stream_id: Option<u64>,
    uni_streams: BTreeMap<u64, UniStreamState>,
    request_streams: BTreeMap<u64, RequestStream>,
}

pub type Http3Connection = Connection;

impl Connection {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            qpack: QpackStreams::new(limits),
            control_stream_id: None,
            encoder_stream_id: None,
            decoder_stream_id: None,
            uni_streams: BTreeMap::new(),
            request_streams: BTreeMap::new(),
        }
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn qpack(&self) -> &QpackStreams {
        &self.qpack
    }

    pub fn qpack_mut(&mut self) -> &mut QpackStreams {
        &mut self.qpack
    }

    pub fn control(&self) -> Option<&ControlStream> {
        let stream_id = self.control_stream_id?;
        match self.uni_streams.get(&stream_id) {
            Some(UniStreamState::Control(stream)) => Some(stream.as_ref()),
            _ => None,
        }
    }

    pub fn control_mut(&mut self) -> Option<&mut ControlStream> {
        let stream_id = self.control_stream_id?;
        match self.uni_streams.get_mut(&stream_id) {
            Some(UniStreamState::Control(stream)) => Some(stream.as_mut()),
            _ => None,
        }
    }

    pub fn request(&self, stream_id: u64) -> Option<&RequestStream> {
        self.request_streams.get(&stream_id)
    }

    pub fn request_mut(&mut self, stream_id: u64) -> Option<&mut RequestStream> {
        self.request_streams.get_mut(&stream_id)
    }

    pub fn stream_count(&self) -> usize {
        self.uni_streams.len() + self.request_streams.len()
    }

    pub fn feed_stream(
        &mut self,
        stream_id: u64,
        data: &[u8],
        end_stream: bool,
    ) -> Result<Vec<Http3Event>> {
        if stream_id & 0x3 >= 0x2 {
            self.feed_uni_stream(stream_id, data, end_stream)
        } else {
            self.feed_request_stream(stream_id, data, end_stream)
        }
    }

    pub fn feed_uni_stream(
        &mut self,
        stream_id: u64,
        data: &[u8],
        end_stream: bool,
    ) -> Result<Vec<Http3Event>> {
        if !self.uni_streams.contains_key(&stream_id) {
            self.ensure_stream_capacity()?;
            self.uni_streams
                .insert(stream_id, UniStreamState::Type(Vec::new()));
        }
        let mut state = match self.uni_streams.remove(&stream_id) {
            Some(state) => state,
            None => return Err(Error::UnknownStream(stream_id)),
        };
        let mut pending = data.to_vec();
        let mut events = Vec::new();
        let outcome = loop {
            match state {
                UniStreamState::Type(mut buffer) => {
                    buffer.extend_from_slice(&pending);
                    pending.clear();
                    match decode_stream_type(&buffer) {
                        Ok((kind, consumed)) => {
                            pending = buffer.split_off(consumed);
                            match kind {
                                UniStreamType::Control => {
                                    if self.control_stream_id.is_some() {
                                        state = UniStreamState::Ignored;
                                        break Err(Error::DuplicateControlStream);
                                    }
                                    self.control_stream_id = Some(stream_id);
                                    state = UniStreamState::Control(Box::new(ControlStream::new(
                                        self.limits,
                                    )));
                                }
                                UniStreamType::QpackEncoder => {
                                    if self.encoder_stream_id.is_some() {
                                        state = UniStreamState::Ignored;
                                        break Err(Error::DuplicateEncoderStream);
                                    }
                                    self.encoder_stream_id = Some(stream_id);
                                    state = UniStreamState::QpackEncoder;
                                }
                                UniStreamType::QpackDecoder => {
                                    if self.decoder_stream_id.is_some() {
                                        state = UniStreamState::Ignored;
                                        break Err(Error::DuplicateDecoderStream);
                                    }
                                    self.decoder_stream_id = Some(stream_id);
                                    state = UniStreamState::QpackDecoder;
                                }
                                UniStreamType::Push => {
                                    state = UniStreamState::Ignored;
                                    break Err(Error::PushStreamNotAllowed);
                                }
                                UniStreamType::Unknown(_) => {
                                    state = UniStreamState::Ignored;
                                }
                            }
                        }
                        Err(Error::Incomplete) => {
                            if end_stream {
                                state = UniStreamState::Ignored;
                                break Err(Error::Incomplete);
                            }
                            state = UniStreamState::Type(buffer);
                            break Ok(events);
                        }
                        Err(error) => {
                            state = UniStreamState::Ignored;
                            break Err(error);
                        }
                    }
                }
                UniStreamState::Control(mut stream) => {
                    let result = if pending.is_empty() {
                        Ok(Vec::new())
                    } else {
                        stream.feed(&pending)
                    };
                    pending.clear();
                    match result {
                        Ok(control_events) => {
                            events.extend(
                                control_events
                                    .into_iter()
                                    .map(|event| map_control_event(stream_id, event)),
                            );
                            state = UniStreamState::Control(stream);
                            if end_stream {
                                break Err(Error::ClosedCriticalStream);
                            }
                            break Ok(events);
                        }
                        Err(error) => {
                            state = UniStreamState::Control(stream);
                            break Err(error);
                        }
                    }
                }
                UniStreamState::QpackEncoder => {
                    if !pending.is_empty() {
                        if let Err(error) = self.qpack.feed_encoder_stream(&pending) {
                            state = UniStreamState::QpackEncoder;
                            break Err(map_qpack_stream_error(error, true));
                        }
                    }
                    state = UniStreamState::QpackEncoder;
                    if end_stream {
                        break Err(Error::ClosedCriticalStream);
                    }
                    break Ok(events);
                }
                UniStreamState::QpackDecoder => {
                    if !pending.is_empty() {
                        if let Err(error) = self.qpack.feed_decoder_stream(&pending) {
                            state = UniStreamState::QpackDecoder;
                            break Err(map_qpack_stream_error(error, false));
                        }
                    }
                    state = UniStreamState::QpackDecoder;
                    if end_stream {
                        break Err(Error::ClosedCriticalStream);
                    }
                    break Ok(events);
                }
                UniStreamState::Ignored => {
                    pending.clear();
                    state = UniStreamState::Ignored;
                    break Ok(events);
                }
            }
        };
        self.uni_streams.insert(stream_id, state);
        outcome
    }

    pub fn feed_request_stream(
        &mut self,
        stream_id: u64,
        data: &[u8],
        end_stream: bool,
    ) -> Result<Vec<Http3Event>> {
        if !self.request_streams.contains_key(&stream_id) {
            self.ensure_stream_capacity()?;
            self.request_streams
                .insert(stream_id, RequestStream::new(stream_id, self.limits));
        }
        let (events, finished) = {
            let stream = self
                .request_streams
                .get_mut(&stream_id)
                .ok_or(Error::UnknownStream(stream_id))?;
            let events = stream
                .feed(data, self.qpack.decoder_mut())
                .map_err(map_decompression_error)?;
            if end_stream {
                stream.end_stream()?;
                (events, true)
            } else {
                (events, false)
            }
        };
        let mut result: Vec<Http3Event> = events
            .into_iter()
            .map(|event| map_request_event(stream_id, event))
            .collect();
        if finished {
            result.push(Http3Event::StreamEnded { stream_id });
        }
        Ok(result)
    }

    fn ensure_stream_capacity(&self) -> Result<()> {
        if self.stream_count() >= self.limits.max_streams {
            return Err(Error::TooManyStreams {
                limit: self.limits.max_streams,
            });
        }
        Ok(())
    }
}

fn map_qpack_stream_error(error: Error, encoder: bool) -> Error {
    match error {
        Error::Qpack(inner) if encoder => Error::QpackEncoderStream(inner),
        Error::Qpack(inner) => Error::QpackDecoderStream(inner),
        other => other,
    }
}

fn map_decompression_error(error: Error) -> Error {
    match error {
        Error::Qpack(crate::Error::Blocked { .. }) => error,
        Error::Qpack(inner) => Error::QpackDecompression(inner),
        other => other,
    }
}

fn map_control_event(stream_id: u64, event: ControlEvent) -> Http3Event {
    match event {
        ControlEvent::Settings(settings) => Http3Event::Settings(settings),
        ControlEvent::GoAway(id) => Http3Event::GoAway(id),
        ControlEvent::MaxPushId(id) => Http3Event::MaxPushId(id),
        ControlEvent::CancelPush(id) => Http3Event::CancelPush(id),
        ControlEvent::Ignored { frame_type } => Http3Event::IgnoredFrame {
            stream_id,
            frame_type,
        },
    }
}

fn map_request_event(stream_id: u64, event: RequestEvent) -> Http3Event {
    match event {
        RequestEvent::Headers(fields) => Http3Event::Headers { stream_id, fields },
        RequestEvent::Data(data) => Http3Event::Data { stream_id, data },
        RequestEvent::Trailers(fields) => Http3Event::Trailers { stream_id, fields },
        RequestEvent::Ignored { frame_type } => Http3Event::IgnoredFrame {
            stream_id,
            frame_type,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_critical_streams_are_rejected() {
        let mut connection = Connection::new(Limits::default());
        connection
            .feed_uni_stream(2, &[UniStreamType::QpackEncoder.code() as u8], false)
            .expect("encoder");
        assert_eq!(
            connection.feed_uni_stream(6, &[UniStreamType::QpackEncoder.code() as u8], false),
            Err(Error::DuplicateEncoderStream)
        );

        let mut connection = Connection::new(Limits::default());
        connection
            .feed_uni_stream(2, &[UniStreamType::QpackDecoder.code() as u8], false)
            .expect("decoder");
        assert_eq!(
            connection.feed_uni_stream(6, &[UniStreamType::QpackDecoder.code() as u8], false),
            Err(Error::DuplicateDecoderStream)
        );
    }

    #[test]
    fn client_push_stream_is_a_connection_error() {
        let mut connection = Connection::new(Limits::default());
        assert_eq!(
            connection.feed_uni_stream(2, &[UniStreamType::Push.code() as u8, 0x00], false),
            Err(Error::PushStreamNotAllowed)
        );
        assert_eq!(
            Error::PushStreamNotAllowed.application_code(),
            crate::http3::application_error::H3_STREAM_CREATION_ERROR
        );
    }

    #[test]
    fn qpack_stream_errors_are_wrapped_with_context() {
        let mut connection = Connection::new(Limits::default());
        let encoder = vec![UniStreamType::QpackEncoder.code() as u8, 0x3f];
        connection
            .feed_uni_stream(2, &encoder, false)
            .expect("partial capacity");
        assert!(matches!(
            connection.feed_uni_stream(2, &[], true),
            Err(Error::ClosedCriticalStream)
        ));

        let mut connection = Connection::new(Limits::default());
        let decoder = vec![UniStreamType::QpackDecoder.code() as u8, 0x00];
        assert!(matches!(
            connection.feed_uni_stream(2, &decoder, false),
            Err(Error::QpackDecoderStream(_))
        ));
    }
}
