//! Потоки QUIC (RFC 9000 §2–4): идентификаторы, состояния и буферы.

use crate::connection::Role;
use crate::error::{Error, Result};
use crate::frame::Direction;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;

pub const DEFAULT_STREAM_WINDOW: u64 = 64 * 1024;
pub const MAX_SEND_BUFFER: usize = 64 * 1024;
const MAX_FRAGMENTS: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamId(u64);

impl StreamId {
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    pub fn new(role: Role, direction: Direction, index: u64) -> Result<Self> {
        if index > (u64::MAX >> 2) {
            return Err(Error::StreamIdOverflow);
        }
        let initiator = match role {
            Role::Client => 0,
            Role::Server => 1,
        };
        let kind = match direction {
            Direction::Bidi => 0,
            Direction::Uni => 2,
        };
        Ok(Self((index << 2) | kind | initiator))
    }

    pub const fn raw(self) -> u64 {
        self.0
    }

    pub const fn index(self) -> u64 {
        self.0 >> 2
    }

    pub const fn direction(self) -> Direction {
        if self.0 & 0x2 == 0 {
            Direction::Bidi
        } else {
            Direction::Uni
        }
    }

    pub const fn initiator(self) -> Role {
        if self.0 & 0x1 == 0 {
            Role::Client
        } else {
            Role::Server
        }
    }

    pub const fn is_local(self, role: Role) -> bool {
        matches!(
            (self.initiator(), role),
            (Role::Client, Role::Client) | (Role::Server, Role::Server)
        )
    }
}

impl fmt::Display for StreamId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamWrite {
    pub accepted: usize,
    pub fin: bool,
    pub blocked: bool,
    pub closed: bool,
}

#[derive(Clone, Debug)]
pub struct Stream {
    id: StreamId,
    pub(crate) send: Option<SendStream>,
    pub(crate) recv: Option<RecvStream>,
    pub(crate) credit_granted: bool,
}

impl Stream {
    pub(crate) fn new(id: StreamId, send_limit: Option<u64>, recv_limit: Option<u64>) -> Self {
        Self {
            id,
            send: send_limit.map(SendStream::new),
            recv: recv_limit.map(RecvStream::new),
            credit_granted: false,
        }
    }

    pub const fn id(&self) -> StreamId {
        self.id
    }

    pub fn send(&self) -> Option<&SendStream> {
        self.send.as_ref()
    }

    pub fn recv(&self) -> Option<&RecvStream> {
        self.recv.as_ref()
    }

    pub fn is_closed(&self) -> bool {
        self.send.as_ref().is_none_or(SendStream::is_closed)
            && self.recv.as_ref().is_none_or(RecvStream::is_closed)
    }

    pub(crate) fn has_send_work(&self) -> bool {
        self.send.as_ref().is_some_and(SendStream::has_work)
            || self.recv.as_ref().is_some_and(|recv| recv.stop_pending)
    }
}

#[derive(Clone, Debug)]
pub struct SendStream {
    pub(crate) max_data: u64,
    pub(crate) offset: u64,
    pub(crate) sent: u64,
    pub(crate) buffer: Vec<u8>,
    pub(crate) fin: bool,
    pub(crate) fin_sent: bool,
    pub(crate) reset: Option<u64>,
    pub(crate) reset_reliable_size: Option<u64>,
    pub(crate) reset_sent: bool,
    pub(crate) stop: Option<u64>,
    pub(crate) write_blocked: bool,
}

impl SendStream {
    pub(crate) fn new(max_data: u64) -> Self {
        Self {
            max_data,
            offset: 0,
            sent: 0,
            buffer: Vec::new(),
            fin: false,
            fin_sent: false,
            reset: None,
            reset_reliable_size: None,
            reset_sent: false,
            stop: None,
            write_blocked: false,
        }
    }

    pub const fn offset(&self) -> u64 {
        self.offset
    }

    pub const fn sent(&self) -> u64 {
        self.sent
    }

    pub fn pending(&self) -> usize {
        self.buffer.len()
    }

    pub const fn is_finished(&self) -> bool {
        self.fin_sent
    }

    pub const fn is_closed(&self) -> bool {
        self.fin_sent || (self.reset_sent && self.buffer.is_empty())
    }

    pub const fn reset_code(&self) -> Option<u64> {
        self.reset
    }

    pub const fn reset_reliable_size(&self) -> Option<u64> {
        self.reset_reliable_size
    }

    pub(crate) fn write(&mut self, data: &[u8], fin: bool, connection_credit: u64) -> StreamWrite {
        if self.reset.is_some() || self.stop.is_some() || self.fin || self.fin_sent {
            return StreamWrite {
                accepted: 0,
                fin: self.fin,
                blocked: false,
                closed: true,
            };
        }
        if data.is_empty() {
            self.fin = fin;
            return StreamWrite {
                accepted: 0,
                fin: self.fin,
                blocked: false,
                closed: false,
            };
        }
        let stream_credit = self.max_data.saturating_sub(self.offset);
        let buffer_room = (MAX_SEND_BUFFER - self.buffer.len()) as u64;
        let allowed = stream_credit
            .min(connection_credit)
            .min(buffer_room)
            .min(data.len() as u64) as usize;
        self.buffer.extend_from_slice(&data[..allowed]);
        self.offset += allowed as u64;
        let blocked = allowed < data.len();
        if blocked {
            self.write_blocked = true;
        }
        if fin && !blocked {
            self.fin = true;
        }
        StreamWrite {
            accepted: allowed,
            fin: self.fin,
            blocked,
            closed: false,
        }
    }

    pub(crate) fn advance(&mut self, len: usize, fin: bool) {
        self.buffer.drain(..len);
        self.sent += len as u64;
        if fin {
            self.fin_sent = true;
        }
    }

    pub(crate) fn has_work(&self) -> bool {
        if self.reset.is_some() {
            if !self.reset_sent {
                return true;
            }
            return self.reset_reliable_size.is_some() && !self.buffer.is_empty();
        }
        !self.buffer.is_empty() || (self.fin && !self.fin_sent)
    }

    pub(crate) fn can_write(&self, connection_credit: u64) -> bool {
        self.reset.is_none()
            && self.stop.is_none()
            && !self.fin
            && !self.fin_sent
            && self.max_data > self.offset
            && connection_credit > 0
            && self.buffer.len() < MAX_SEND_BUFFER
    }
}

#[derive(Clone, Debug)]
pub struct RecvStream {
    pub(crate) max_data: u64,
    pub(crate) window: u64,
    pub(crate) highest: u64,
    pub(crate) read_offset: u64,
    pub(crate) received: u64,
    fragments: BTreeMap<u64, Vec<u8>>,
    ready: VecDeque<u8>,
    pub(crate) final_size: Option<u64>,
    pub(crate) reset: Option<u64>,
    pub(crate) reset_reliable_size: Option<u64>,
    pub(crate) stop_sent: bool,
    pub(crate) stop_pending: bool,
    pub(crate) stop_code: u64,
    pub(crate) fin_emitted: bool,
}

impl RecvStream {
    pub(crate) fn new(max_data: u64) -> Self {
        Self {
            max_data,
            window: max_data,
            highest: 0,
            read_offset: 0,
            received: 0,
            fragments: BTreeMap::new(),
            ready: VecDeque::new(),
            final_size: None,
            reset: None,
            reset_reliable_size: None,
            stop_sent: false,
            stop_pending: false,
            stop_code: 0,
            fin_emitted: false,
        }
    }

    pub const fn max_data(&self) -> u64 {
        self.max_data
    }

    pub const fn read_offset(&self) -> u64 {
        self.read_offset
    }

    pub const fn final_size(&self) -> Option<u64> {
        self.final_size
    }

    pub const fn reset_code(&self) -> Option<u64> {
        self.reset
    }

    pub const fn reset_reliable_size(&self) -> Option<u64> {
        self.reset_reliable_size
    }

    pub fn available(&self) -> usize {
        self.ready.len()
    }

    pub fn is_finished(&self) -> bool {
        self.final_size == Some(self.read_offset)
    }

    pub fn is_closed(&self) -> bool {
        self.reset.is_some() || self.stop_sent || self.is_finished()
    }

    pub(crate) fn receive(&mut self, offset: u64, data: &[u8], fin: bool) -> Result<RecvOutcome> {
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(Error::LengthExceedsPacket)?;
        if end > self.max_data {
            return Err(Error::FlowControl("превышен MAX_STREAM_DATA"));
        }
        if let Some(final_size) = self.final_size {
            if end > final_size {
                return Err(Error::FinalSize("данные за final size"));
            }
            if fin && end != final_size {
                return Err(Error::FinalSize("конфликтующий FIN"));
            }
        } else if fin {
            if end < self.highest {
                return Err(Error::FinalSize("final size меньше принятого"));
            }
            self.final_size = Some(end);
        }
        self.highest = self.highest.max(end);
        let end = match self.reset_reliable_size {
            Some(limit) => {
                if offset >= limit {
                    return Ok(RecvOutcome {
                        highest: self.highest,
                        readable: false,
                    });
                }
                end.min(limit)
            }
            None => end,
        };
        let data = &data[..(end - offset) as usize];
        let mut readable = false;
        if end <= self.received {
            return Ok(RecvOutcome {
                highest: self.highest,
                readable,
            });
        }
        if offset <= self.received {
            let skip = (self.received - offset) as usize;
            self.ready.extend(&data[skip..]);
            self.received = end;
            readable = true;
            self.drain_fragments();
        } else {
            self.store_fragment(offset, data)?;
        }
        Ok(RecvOutcome {
            highest: self.highest,
            readable,
        })
    }

    fn store_fragment(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        if self.fragments.len() >= MAX_FRAGMENTS {
            return Err(Error::BufferLimit);
        }
        let buffered: usize = self.fragments.values().map(Vec::len).sum();
        let limit = usize::try_from(self.max_data).unwrap_or(usize::MAX);
        if buffered.saturating_add(data.len()) > limit {
            return Err(Error::BufferLimit);
        }
        self.fragments
            .entry(offset)
            .or_insert_with(|| data.to_vec());
        Ok(())
    }

    fn drain_fragments(&mut self) {
        while let Some((&offset, _)) = self.fragments.iter().next() {
            if offset > self.received {
                break;
            }
            let Some(chunk) = self.fragments.remove(&offset) else {
                break;
            };
            let end = offset.saturating_add(chunk.len() as u64);
            if end <= self.received {
                continue;
            }
            let skip = (self.received - offset) as usize;
            self.ready.extend(&chunk[skip..]);
            self.received = end;
        }
    }

    pub(crate) fn read(&mut self, buf: &mut [u8]) -> usize {
        let mut len = 0;
        while len < buf.len() {
            let Some(byte) = self.ready.pop_front() else {
                break;
            };
            buf[len] = byte;
            len += 1;
        }
        self.read_offset += len as u64;
        len
    }

    pub(crate) fn reset_received(&mut self, code: u64, final_size: u64) -> Result<bool> {
        if let Some(existing_code) = self.reset {
            if self.reset_reliable_size.is_some() {
                if self.final_size != Some(final_size) || existing_code != code {
                    return Err(Error::StreamState("RESET_STREAM изменил параметры сброса"));
                }
                self.reset_reliable_size = None;
                self.ready.clear();
                self.fragments.clear();
                return Ok(true);
            }
            return Ok(false);
        }
        if let Some(existing) = self.final_size {
            if existing != final_size {
                return Err(Error::FinalSize("RESET_STREAM не совпадает с FIN"));
            }
        }
        if final_size < self.highest || final_size < self.read_offset {
            return Err(Error::FinalSize("final size меньше принятого"));
        }
        self.final_size = Some(final_size);
        self.highest = self.highest.max(final_size);
        self.reset = Some(code);
        self.reset_reliable_size = None;
        self.ready.clear();
        self.fragments.clear();
        Ok(true)
    }

    pub(crate) fn reset_at_received(
        &mut self,
        code: u64,
        final_size: u64,
        reliable_size: u64,
    ) -> Result<ResetAtOutcome> {
        if reliable_size > final_size {
            return Err(Error::MalformedFrame("reliable_size больше final_size"));
        }
        if let Some(existing_code) = self.reset {
            if self.final_size != Some(final_size) || existing_code != code {
                return Err(Error::StreamState(
                    "RESET_STREAM_AT изменил параметры сброса",
                ));
            }
            let Some(existing_limit) = self.reset_reliable_size else {
                return Ok(ResetAtOutcome {
                    changed: false,
                    readable: false,
                });
            };
            if reliable_size >= existing_limit {
                return Ok(ResetAtOutcome {
                    changed: false,
                    readable: self.available() > 0,
                });
            }
            self.reset_reliable_size = Some(reliable_size);
            self.truncate_to_reliable(reliable_size);
            return Ok(ResetAtOutcome {
                changed: true,
                readable: self.available() > 0,
            });
        }
        if let Some(existing) = self.final_size {
            if existing != final_size {
                return Err(Error::FinalSize("RESET_STREAM_AT не совпадает с FIN"));
            }
        }
        if final_size < self.highest || final_size < self.read_offset {
            return Err(Error::FinalSize("final size меньше принятого"));
        }
        self.final_size = Some(final_size);
        self.highest = self.highest.max(final_size);
        self.reset = Some(code);
        self.reset_reliable_size = Some(reliable_size);
        self.truncate_to_reliable(reliable_size);
        Ok(ResetAtOutcome {
            changed: true,
            readable: self.available() > 0,
        })
    }

    fn truncate_to_reliable(&mut self, limit: u64) {
        let allowed = usize::try_from(limit.saturating_sub(self.read_offset)).unwrap_or(usize::MAX);
        self.ready.truncate(allowed);
        let fragments = std::mem::take(&mut self.fragments);
        for (offset, mut data) in fragments {
            if offset >= limit {
                continue;
            }
            let max_len = limit - offset;
            if data.len() as u64 > max_len {
                data.truncate(usize::try_from(max_len).unwrap_or(usize::MAX));
            }
            if !data.is_empty() {
                self.fragments.insert(offset, data);
            }
        }
        self.received = self.received.min(limit);
    }

    pub(crate) fn reliable_reset_complete(&self) -> bool {
        match (self.reset, self.reset_reliable_size) {
            (Some(_), Some(limit)) => self.read_offset >= limit && self.received >= limit,
            _ => false,
        }
    }

    pub(crate) fn stop(&mut self, code: u64) {
        self.stop_sent = true;
        self.stop_pending = true;
        self.stop_code = code;
        self.ready.clear();
        self.fragments.clear();
    }

    pub(crate) fn grant(&mut self) -> Option<u64> {
        if self.window == 0 {
            return None;
        }
        if self.max_data.saturating_sub(self.highest) >= self.window / 2 {
            return None;
        }
        let limit = self
            .highest
            .max(self.read_offset.saturating_add(self.window));
        if limit <= self.max_data {
            return None;
        }
        self.max_data = limit;
        Some(limit)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RecvOutcome {
    pub highest: u64,
    pub readable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResetAtOutcome {
    pub changed: bool,
    pub readable: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_id_layout_roundtrip() {
        for role in [Role::Client, Role::Server] {
            for direction in [Direction::Bidi, Direction::Uni] {
                for index in [0, 1, 7, 1_000] {
                    let id = StreamId::new(role, direction, index).expect("id");
                    assert_eq!(id.initiator(), role);
                    assert_eq!(id.direction(), direction);
                    assert_eq!(id.index(), index);
                    assert!(id.is_local(role));
                    assert_eq!(StreamId::from_raw(id.raw()), id);
                }
            }
        }
        assert!(StreamId::new(Role::Client, Direction::Bidi, u64::MAX).is_err());
    }

    #[test]
    fn send_stream_respects_stream_and_connection_credit() {
        let mut send = SendStream::new(4);
        let written = send.write(b"abcdef", false, 3);
        assert_eq!(written.accepted, 3);
        assert!(written.blocked);
        let written = send.write(b"def", false, 10);
        assert_eq!(written.accepted, 1);
        assert!(written.blocked);
        let written = send.write(b"ef", true, 10);
        assert_eq!(written.accepted, 0);
        assert!(written.blocked);
        send.advance(4, false);
        let written = send.write(b"x", true, 10);
        assert_eq!(written.accepted, 0);
        assert!(written.blocked);
        let written = send.write(b"", true, 0);
        assert_eq!(written.accepted, 0);
        assert!(!written.closed);
    }

    #[test]
    fn recv_stream_reassembles_out_of_order_segments() {
        let mut recv = RecvStream::new(64);
        assert!(!recv.receive(6, b"ghi", false).expect("fragment").readable);
        assert!(!recv.receive(3, b"def", false).expect("fragment").readable);
        let outcome = recv.receive(0, b"abc", false).expect("contiguous");
        assert!(outcome.readable);
        assert_eq!(outcome.highest, 9);
        recv.receive(9, b"", true).expect("fin");
        assert_eq!(recv.final_size(), Some(9));
        let mut buf = [0u8; 16];
        assert_eq!(recv.read(&mut buf), 9);
        assert_eq!(&buf[..9], b"abcdefghi");
        assert!(recv.is_finished());
    }

    #[test]
    fn recv_stream_handles_duplicates_and_overlaps() {
        let mut recv = RecvStream::new(64);
        recv.receive(0, b"abc", false).expect("first");
        let duplicate = recv.receive(0, b"abc", false).expect("duplicate");
        assert!(!duplicate.readable);
        assert!(!recv.receive(8, b"ijk", false).expect("fragment").readable);
        recv.receive(3, b"defghij", false).expect("overlap");
        let mut buf = [0u8; 16];
        assert_eq!(recv.read(&mut buf), 11);
        assert_eq!(&buf[..11], b"abcdefghijk");
    }

    #[test]
    fn recv_stream_enforces_flow_control_and_final_size() {
        let mut recv = RecvStream::new(8);
        assert_eq!(
            recv.receive(0, b"abcdefghij", false),
            Err(Error::FlowControl("превышен MAX_STREAM_DATA"))
        );
        recv.receive(2, b"cdef", true).expect("fin");
        assert_eq!(
            recv.receive(5, b"fg", false),
            Err(Error::FinalSize("данные за final size"))
        );
        assert_eq!(recv.final_size(), Some(6));
        recv.receive(0, b"abc", false).expect("prefix");
        let mut buf = [0u8; 8];
        assert_eq!(recv.read(&mut buf), 6);
        assert_eq!(&buf[..6], b"abcdef");
        assert!(recv.is_finished());
    }

    #[test]
    fn recv_stream_reset_validates_final_size() {
        let mut recv = RecvStream::new(64);
        recv.receive(0, b"abc", false).expect("data");
        assert!(recv.reset_received(7, 2).is_err());
        recv.reset_received(7, 3).expect("reset");
        assert_eq!(recv.reset_code(), Some(7));
        assert!(recv.is_closed());
        assert_eq!(recv.final_size(), Some(3));
    }

    #[test]
    fn recv_stream_grant_updates_window() {
        let mut recv = RecvStream::new(8);
        assert_eq!(recv.grant(), None);
        recv.receive(0, b"abcdefgh", false).expect("data");
        let mut buf = [0u8; 4];
        assert_eq!(recv.read(&mut buf), 4);
        assert_eq!(recv.grant(), Some(12));
        assert_eq!(recv.max_data(), 12);
    }

    #[test]
    fn send_stream_blocked_flags_clear_when_credit_grows() {
        let mut send = SendStream::new(2);
        let written = send.write(b"abcd", false, 2);
        assert_eq!(written.accepted, 2);
        assert!(written.blocked);
        assert!(!send.can_write(0));
        send.max_data = 4;
        assert!(send.can_write(2));
        let written = send.write(b"cd", true, 2);
        assert_eq!(written.accepted, 2);
        assert!(written.fin);
        assert!(!written.blocked);
    }
}
