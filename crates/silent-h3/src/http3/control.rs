use std::collections::BTreeSet;

use crate::http3::error::{Error, Result};
use crate::http3::frame::{Frame, FrameType};
use crate::http3::limits::Limits;
use crate::http3::settings::Settings;
use crate::http3::varint::decode_varint;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlEvent {
    Settings(Settings),
    GoAway(u64),
    MaxPushId(u64),
    CancelPush(u64),
    Ignored { frame_type: u64 },
}

#[derive(Debug)]
pub struct ControlStream {
    limits: Limits,
    buffer: Vec<u8>,
    outbound: Vec<u8>,
    settings: Option<Settings>,
    goaway: Option<u64>,
    max_push_id: Option<u64>,
    cancelled_push: BTreeSet<u64>,
    push_enabled: bool,
    sent_settings: bool,
    last_goaway_sent: Option<u64>,
    cancelled_push_sent: BTreeSet<u64>,
}

impl ControlStream {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            buffer: Vec::new(),
            outbound: Vec::new(),
            settings: None,
            goaway: None,
            max_push_id: None,
            cancelled_push: BTreeSet::new(),
            push_enabled: false,
            sent_settings: false,
            last_goaway_sent: None,
            cancelled_push_sent: BTreeSet::new(),
        }
    }

    pub fn with_push_enabled(mut self, enabled: bool) -> Self {
        self.push_enabled = enabled;
        self
    }

    pub fn settings(&self) -> Option<&Settings> {
        self.settings.as_ref()
    }

    pub fn goaway(&self) -> Option<u64> {
        self.goaway
    }

    pub fn max_push_id(&self) -> Option<u64> {
        self.max_push_id
    }

    pub fn cancelled_push_ids(&self) -> &BTreeSet<u64> {
        &self.cancelled_push
    }

    pub fn pending_outbound_len(&self) -> usize {
        self.outbound.len()
    }

    pub fn take_outbound(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.outbound)
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<Vec<ControlEvent>> {
        let total = self
            .buffer
            .len()
            .checked_add(data.len())
            .ok_or(Error::VarintOverflow)?;
        if total > self.limits.max_control_buffer {
            return Err(Error::ControlBufferTooLarge {
                limit: self.limits.max_control_buffer,
            });
        }
        self.buffer.extend_from_slice(data);
        let mut events = Vec::new();
        loop {
            match Frame::decode(&self.buffer, self.limits.max_frame_size) {
                Ok((frame, consumed)) => {
                    self.buffer.drain(..consumed);
                    match self.handle(frame) {
                        Ok(event) => events.push(event),
                        Err(error) => {
                            self.buffer.clear();
                            return Err(error);
                        }
                    }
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

    pub fn send_frame(&mut self, frame: &Frame) -> Result<()> {
        frame.encode(&mut self.outbound)
    }

    pub fn send_settings(&mut self, settings: &Settings) -> Result<()> {
        if self.sent_settings {
            return Err(Error::DuplicateSettings);
        }
        let frame = settings.frame()?;
        self.send_frame(&frame)?;
        self.sent_settings = true;
        Ok(())
    }

    pub fn send_goaway(&mut self, id: u64) -> Result<()> {
        if !self.sent_settings {
            return Err(Error::MissingSettings);
        }
        if let Some(previous) = self.last_goaway_sent {
            if id > previous {
                return Err(Error::GoAwayIncreases { previous, id });
            }
        }
        let mut payload = Vec::new();
        crate::http3::varint::encode_varint(id, &mut payload)?;
        self.send_frame(&Frame::new(FrameType::GoAway, payload))?;
        self.last_goaway_sent = Some(id);
        Ok(())
    }

    pub fn send_max_push_id(&mut self, id: u64) -> Result<()> {
        if !self.sent_settings {
            return Err(Error::MissingSettings);
        }
        let mut payload = Vec::new();
        crate::http3::varint::encode_varint(id, &mut payload)?;
        self.send_frame(&Frame::new(FrameType::MaxPushId, payload))
    }

    pub fn send_cancel_push(&mut self, id: u64) -> Result<()> {
        if !self.sent_settings {
            return Err(Error::MissingSettings);
        }
        if !self.cancelled_push_sent.insert(id) {
            return Err(Error::DuplicateCancelPush(id));
        }
        let mut payload = Vec::new();
        crate::http3::varint::encode_varint(id, &mut payload)?;
        self.send_frame(&Frame::new(FrameType::CancelPush, payload))
    }

    fn handle(&mut self, frame: Frame) -> Result<ControlEvent> {
        if frame.frame_type == FrameType::Settings {
            if self.settings.is_some() {
                return Err(Error::DuplicateSettings);
            }
            let settings = Settings::decode(&frame.payload)?;
            self.settings = Some(settings.clone());
            return Ok(ControlEvent::Settings(settings));
        }
        if self.settings.is_none() {
            return Err(Error::MissingSettings);
        }
        match frame.frame_type {
            FrameType::GoAway => {
                let id = single_varint(&frame)?;
                if let Some(previous) = self.goaway {
                    if id > previous {
                        return Err(Error::GoAwayIncreases { previous, id });
                    }
                }
                self.goaway = Some(id);
                Ok(ControlEvent::GoAway(id))
            }
            FrameType::MaxPushId => {
                let id = single_varint(&frame)?;
                if !self.push_enabled {
                    return Err(Error::PushNotAllowed);
                }
                if let Some(previous) = self.max_push_id {
                    if id < previous {
                        return Err(Error::MaxPushIdDecreases { previous, id });
                    }
                }
                self.max_push_id = Some(id);
                Ok(ControlEvent::MaxPushId(id))
            }
            FrameType::CancelPush => {
                let id = single_varint(&frame)?;
                if !self.push_enabled {
                    return Err(Error::PushNotAllowed);
                }
                if !self.cancelled_push.insert(id) {
                    return Err(Error::DuplicateCancelPush(id));
                }
                Ok(ControlEvent::CancelPush(id))
            }
            FrameType::Unknown(code) => Ok(ControlEvent::Ignored { frame_type: code }),
            other => Err(Error::FrameUnexpected {
                frame_type: other.code(),
                stream_id: None,
            }),
        }
    }
}

fn single_varint(frame: &Frame) -> Result<u64> {
    let (value, consumed) =
        decode_varint(&frame.payload).map_err(|_| Error::InvalidFramePayload {
            frame_type: frame.frame_type.code(),
        })?;
    if consumed != frame.payload.len() {
        return Err(Error::InvalidFramePayload {
            frame_type: frame.frame_type.code(),
        });
    }
    Ok(value)
}
