use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::Arc;

use bytes::Bytes;
use silent_h3::{
    ControlStream, Field, Frame, FrameType, Http3Connection, Http3Error, Http3Event,
    Limits as H3Limits, Settings, UniStreamType,
};
use silent_http::{
    BodyKind, HeaderName, HeaderValue, Headers, HttpError, Limits, Method, RequestHead, StatusCode,
    Version,
};
use silent_webtransport::WebTransportRequest;

use crate::h2::is_connection_specific;
use crate::service::{Request, Response};
use crate::webtransport::{
    ConnectDecision, Route, StreamReset, WebTransportConfig, WebTransportService,
    WebTransportSessions, WebTransportSetup,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    Http3(Http3Error),
    Qpack(silent_h3::Error),
    Http(HttpError),
    NotStarted,
    AlreadyStarted,
    UnknownStream(u64),
    Malformed(&'static str),
    HeadersTooLarge,
    BodyTooLarge,
    WebTransport(&'static str),
    SessionLimit,
    StreamLimit,
    DatagramTooLarge,
}

impl fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http3(error) => write!(formatter, "HTTP/3: {error}"),
            Self::Qpack(error) => write!(formatter, "QPACK: {error}"),
            Self::Http(HttpError::BodyTooLarge) => {
                formatter.write_str("тело запроса слишком велико")
            }
            Self::Http(HttpError::TooManyHeaders) => {
                formatter.write_str("слишком много заголовков")
            }
            Self::Http(error) => write!(formatter, "HTTP: {}", error.message()),
            Self::NotStarted => formatter.write_str("HTTP/3 сессия не запущена"),
            Self::AlreadyStarted => formatter.write_str("HTTP/3 сессия уже запущена"),
            Self::UnknownStream(stream_id) => {
                write!(formatter, "неизвестный поток {stream_id}")
            }
            Self::Malformed(reason) => write!(formatter, "некорректный запрос: {reason}"),
            Self::HeadersTooLarge => formatter.write_str("блок заголовков слишком велик"),
            Self::BodyTooLarge => formatter.write_str("тело запроса слишком велико"),
            Self::WebTransport(reason) => write!(formatter, "WebTransport: {reason}"),
            Self::SessionLimit => formatter.write_str("превышен лимит WebTransport сессий"),
            Self::StreamLimit => formatter.write_str("превышен лимит WebTransport streams"),
            Self::DatagramTooLarge => formatter.write_str("datagram слишком велик"),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<Http3Error> for SessionError {
    fn from(error: Http3Error) -> Self {
        Self::Http3(error)
    }
}

impl From<silent_h3::Error> for SessionError {
    fn from(error: silent_h3::Error) -> Self {
        Self::Qpack(error)
    }
}

impl From<HttpError> for SessionError {
    fn from(error: HttpError) -> Self {
        Self::Http(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerStreams {
    pub control: u64,
    pub qpack_encoder: u64,
    pub qpack_decoder: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundFrame {
    pub stream_id: u64,
    pub data: Vec<u8>,
    pub fin: bool,
}

#[derive(Debug, Clone)]
pub struct Http3Request {
    pub stream_id: u64,
    pub request: Request,
}

#[derive(Debug)]
struct IncomingRequest {
    head: Option<RequestHead>,
    body: Vec<u8>,
}

pub struct Http3Session {
    limits: Limits,
    h3: Http3Connection,
    control: ControlStream,
    control_id: Option<u64>,
    encoder_id: Option<u64>,
    decoder_id: Option<u64>,
    requests: BTreeMap<u64, IncomingRequest>,
    methods: BTreeMap<u64, Method>,
    outbound: VecDeque<OutboundFrame>,
    peer_goaway: Option<u64>,
    webtransport: Option<WebTransportSessions>,
    started: bool,
}

impl fmt::Debug for Http3Session {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Http3Session")
            .field("started", &self.started)
            .field("streams", &self.h3.stream_count())
            .field("outbound", &self.outbound.len())
            .finish()
    }
}

impl Http3Session {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            h3: Http3Connection::new(h3_limits(&limits)),
            control: ControlStream::new(h3_limits(&limits)),
            control_id: None,
            encoder_id: None,
            decoder_id: None,
            requests: BTreeMap::new(),
            methods: BTreeMap::new(),
            outbound: VecDeque::new(),
            peer_goaway: None,
            webtransport: None,
            started: false,
        }
    }

    pub fn webtransport(
        limits: Limits,
        handler: Arc<dyn WebTransportService>,
        config: WebTransportConfig,
    ) -> Self {
        let mut session = Self::new(limits);
        session.webtransport = Some(WebTransportSessions::new(WebTransportSetup {
            handler,
            config,
        }));
        session
    }

    pub fn with_webtransport(
        mut self,
        handler: Arc<dyn WebTransportService>,
        config: WebTransportConfig,
    ) -> Self {
        self.webtransport = Some(WebTransportSessions::new(WebTransportSetup {
            handler,
            config,
        }));
        self
    }

    pub fn is_started(&self) -> bool {
        self.started
    }

    pub fn peer_goaway(&self) -> Option<u64> {
        self.peer_goaway
    }

    pub fn start(&mut self, streams: ServerStreams) -> Result<(), SessionError> {
        if self.started {
            return Err(SessionError::AlreadyStarted);
        }
        let mut settings = Settings::new();
        settings.set_qpack_max_table_capacity(0)?;
        settings.set_qpack_blocked_streams(0)?;
        settings.set_h3_datagram(true)?;
        settings.set_enable_connect_protocol(true)?;
        if let Some(webtransport) = self.webtransport.as_ref() {
            settings.set_wt_enabled(true)?;
            let flow = webtransport.local_flow_settings();
            settings.set_wt_initial_max_data(flow.initial_max_data)?;
            settings.set_wt_initial_max_streams_bidi(flow.initial_max_streams_bidi)?;
            settings.set_wt_initial_max_streams_uni(flow.initial_max_streams_uni)?;
        }
        self.control.send_settings(&settings)?;
        self.h3.qpack_mut().set_capacity(0)?;

        let control = prefixed_stream(UniStreamType::Control, self.control.take_outbound())?;
        self.control_id = Some(streams.control);
        self.outbound.push_back(OutboundFrame {
            stream_id: streams.control,
            data: control,
            fin: false,
        });

        let encoder = prefixed_stream(
            UniStreamType::QpackEncoder,
            self.h3.qpack_mut().take_encoder_stream(),
        )?;
        self.encoder_id = Some(streams.qpack_encoder);
        self.outbound.push_back(OutboundFrame {
            stream_id: streams.qpack_encoder,
            data: encoder,
            fin: false,
        });

        let decoder = prefixed_stream(
            UniStreamType::QpackDecoder,
            self.h3.qpack_mut().take_decoder_stream(),
        )?;
        self.decoder_id = Some(streams.qpack_decoder);
        self.outbound.push_back(OutboundFrame {
            stream_id: streams.qpack_decoder,
            data: decoder,
            fin: false,
        });

        self.started = true;
        Ok(())
    }

    pub fn feed_stream(
        &mut self,
        stream_id: u64,
        data: &[u8],
        end_stream: bool,
    ) -> Result<Vec<Http3Request>, SessionError> {
        self.feed_stream_with(stream_id, data, end_stream, false)
    }

    pub fn feed_stream_with(
        &mut self,
        stream_id: u64,
        data: &[u8],
        end_stream: bool,
        early: bool,
    ) -> Result<Vec<Http3Request>, SessionError> {
        if !self.started {
            return Err(SessionError::NotStarted);
        }
        let route = match self.webtransport.as_mut() {
            Some(webtransport) => webtransport.feed_stream(stream_id, data, end_stream, early)?,
            None => Route::Http(None),
        };
        let buffered: Vec<u8>;
        let payload: &[u8] = match route {
            Route::Http(Some(data)) => {
                buffered = data;
                &buffered
            }
            Route::Http(None) => data,
            Route::Pending | Route::Handled => return Ok(Vec::new()),
        };
        let events = self
            .h3
            .feed_stream(stream_id, payload, end_stream)
            .map_err(map_h3_error)?;
        let mut requests = Vec::new();
        for event in events {
            match event {
                Http3Event::Headers { stream_id, fields } => {
                    if self.handle_webtransport_headers(stream_id, &fields, early)? {
                        continue;
                    }
                    let head = decode_request(&fields, &self.limits)?;
                    self.requests.insert(
                        stream_id,
                        IncomingRequest {
                            head: Some(head),
                            body: Vec::new(),
                        },
                    );
                }
                Http3Event::Data { stream_id, data } => {
                    if self
                        .webtransport
                        .as_ref()
                        .is_some_and(|webtransport| webtransport.is_connect_stream(stream_id))
                    {
                        if let Some(webtransport) = self.webtransport.as_mut() {
                            webtransport.feed_connect(stream_id, &data, false)?;
                        }
                        continue;
                    }
                    self.append_body(stream_id, &data)?;
                }
                Http3Event::Trailers { fields, .. } => {
                    validate_trailers(&fields, &self.limits)?;
                }
                Http3Event::StreamEnded { stream_id } => {
                    if self
                        .webtransport
                        .as_ref()
                        .is_some_and(|webtransport| webtransport.is_connect_stream(stream_id))
                    {
                        if let Some(webtransport) = self.webtransport.as_mut() {
                            webtransport.feed_connect(stream_id, &[], true)?;
                        }
                        continue;
                    }
                    if let Some(entry) = self.requests.remove(&stream_id) {
                        let head = entry
                            .head
                            .ok_or(SessionError::Malformed("нет заголовков запроса"))?;
                        self.methods.insert(stream_id, head.method.clone());
                        requests.push(Http3Request {
                            stream_id,
                            request: Request::new(head, Bytes::from(entry.body)),
                        });
                    }
                }
                Http3Event::GoAway(id) => self.peer_goaway = Some(id),
                Http3Event::Settings(settings) => {
                    if let Some(webtransport) = self.webtransport.as_mut() {
                        webtransport.set_peer_settings(&settings);
                    }
                }
                Http3Event::MaxPushId(_)
                | Http3Event::CancelPush(_)
                | Http3Event::IgnoredFrame { .. } => {}
            }
        }
        Ok(requests)
    }

    pub fn respond(&mut self, stream_id: u64, response: &Response) -> Result<(), SessionError> {
        if !self.started {
            return Err(SessionError::NotStarted);
        }
        if self.h3.request(stream_id).is_none() {
            return Err(SessionError::UnknownStream(stream_id));
        }
        let head_only = matches!(self.methods.get(&stream_id), Some(Method::Head));
        let body_allowed = response.status.allows_body();
        let body: &[u8] = if body_allowed && !head_only {
            response.body.as_ref()
        } else {
            &[]
        };
        if u64::try_from(body.len()).unwrap_or(u64::MAX) > self.limits.max_body_bytes {
            return Err(SessionError::BodyTooLarge);
        }
        let content_length = body_allowed.then_some(response.body.len());
        let fields = response_fields(response, content_length);
        let block = self
            .h3
            .qpack_mut()
            .encoder_mut()
            .encode_field_section(stream_id, &fields)?;
        if block.len() > self.h3.limits().max_header_block {
            return Err(SessionError::HeadersTooLarge);
        }
        let outbound = {
            let stream = self
                .h3
                .request_mut(stream_id)
                .ok_or(SessionError::UnknownStream(stream_id))?;
            stream.send_frame(&Frame::new(FrameType::Headers, block))?;
            if !body.is_empty() {
                stream.send_frame(&Frame::new(FrameType::Data, body.to_vec()))?;
            }
            stream.take_outbound()
        };
        self.methods.remove(&stream_id);
        self.outbound.push_back(OutboundFrame {
            stream_id,
            data: outbound,
            fin: true,
        });
        self.flush_streams();
        Ok(())
    }

    pub fn respond_stream(
        &mut self,
        stream_id: u64,
        status: StatusCode,
        headers: &Headers,
    ) -> Result<(), SessionError> {
        if !self.started {
            return Err(SessionError::NotStarted);
        }
        if self.h3.request(stream_id).is_none() {
            return Err(SessionError::UnknownStream(stream_id));
        }
        let head_only = matches!(self.methods.get(&stream_id), Some(Method::Head));
        let body_allowed = status.allows_body() && !head_only;
        let fields = fields_for(status, headers, None);
        let block = self
            .h3
            .qpack_mut()
            .encoder_mut()
            .encode_field_section(stream_id, &fields)?;
        if block.len() > self.h3.limits().max_header_block {
            return Err(SessionError::HeadersTooLarge);
        }
        let outbound = {
            let stream = self
                .h3
                .request_mut(stream_id)
                .ok_or(SessionError::UnknownStream(stream_id))?;
            stream.send_frame(&Frame::new(FrameType::Headers, block))?;
            stream.take_outbound()
        };
        self.methods.remove(&stream_id);
        self.outbound.push_back(OutboundFrame {
            stream_id,
            data: outbound,
            fin: !body_allowed,
        });
        self.flush_streams();
        Ok(())
    }

    pub fn send_stream_data(
        &mut self,
        stream_id: u64,
        data: &[u8],
        fin: bool,
    ) -> Result<(), SessionError> {
        if !self.started {
            return Err(SessionError::NotStarted);
        }
        if self.h3.request(stream_id).is_none() {
            return Err(SessionError::UnknownStream(stream_id));
        }
        let outbound = if data.is_empty() {
            Vec::new()
        } else {
            let stream = self
                .h3
                .request_mut(stream_id)
                .ok_or(SessionError::UnknownStream(stream_id))?;
            stream.send_frame(&Frame::new(FrameType::Data, data.to_vec()))?;
            stream.take_outbound()
        };
        if !outbound.is_empty() || fin {
            self.outbound.push_back(OutboundFrame {
                stream_id,
                data: outbound,
                fin,
            });
        }
        self.flush_streams();
        Ok(())
    }

    fn handle_webtransport_headers(
        &mut self,
        stream_id: u64,
        fields: &[Field],
        early: bool,
    ) -> Result<bool, SessionError> {
        let Some(webtransport) = self.webtransport.as_mut() else {
            return Ok(false);
        };
        let Ok(request) = WebTransportRequest::parse(fields) else {
            return Ok(false);
        };
        if early {
            let _ = self.respond(stream_id, &Response::empty(StatusCode::TOO_EARLY));
            return Ok(true);
        }
        let decision = webtransport.start_session(stream_id, &request);
        match decision {
            ConnectDecision::Accepted(fields) => {
                self.respond_connect_fields(stream_id, &fields)?;
            }
            ConnectDecision::Rejected(status) => {
                let _ = self.respond(stream_id, &Response::empty(status));
            }
        }
        Ok(true)
    }

    fn respond_connect_fields(
        &mut self,
        stream_id: u64,
        fields: &[Field],
    ) -> Result<(), SessionError> {
        if self.h3.request(stream_id).is_none() {
            return Err(SessionError::UnknownStream(stream_id));
        }
        let block = self
            .h3
            .qpack_mut()
            .encoder_mut()
            .encode_field_section(stream_id, fields)?;
        let outbound = {
            let stream = self
                .h3
                .request_mut(stream_id)
                .ok_or(SessionError::UnknownStream(stream_id))?;
            stream.send_frame(&Frame::new(FrameType::Headers, block))?;
            stream.take_outbound()
        };
        self.outbound.push_back(OutboundFrame {
            stream_id,
            data: outbound,
            fin: false,
        });
        self.flush_streams();
        Ok(())
    }

    pub fn feed_datagram(&mut self, data: &[u8]) -> Result<(), SessionError> {
        let Some(webtransport) = self.webtransport.as_mut() else {
            return Ok(());
        };
        if data.len() > webtransport.max_datagram_size() {
            return Err(SessionError::DatagramTooLarge);
        }
        webtransport.feed_datagram(data)
    }

    pub fn poll_datagram_outbound(&mut self) -> Option<Vec<u8>> {
        self.webtransport
            .as_mut()
            .and_then(|webtransport| webtransport.poll_datagram())
    }

    pub fn poll_reset(&mut self) -> Option<StreamReset> {
        self.webtransport
            .as_mut()
            .and_then(|webtransport| webtransport.poll_reset())
    }

    pub fn abort(&mut self, stream_id: u64) {
        self.requests.remove(&stream_id);
        self.methods.remove(&stream_id);
        self.outbound.retain(|frame| frame.stream_id != stream_id);
        if let Some(webtransport) = self.webtransport.as_mut() {
            webtransport.on_stream_reset(stream_id);
        }
    }

    pub fn discard(&mut self, stream_id: u64) {
        self.requests.remove(&stream_id);
        self.methods.remove(&stream_id);
    }

    pub fn send_goaway(&mut self, id: u64) -> Result<(), SessionError> {
        self.control.send_goaway(id)?;
        self.flush_streams();
        Ok(())
    }

    pub fn poll_outbound(&mut self) -> Option<OutboundFrame> {
        if let Some(frame) = self.outbound.pop_front() {
            return Some(frame);
        }
        self.webtransport
            .as_mut()
            .and_then(|webtransport| webtransport.poll_outbound())
    }

    pub fn has_outbound(&self) -> bool {
        !self.outbound.is_empty()
            || self
                .webtransport
                .as_ref()
                .is_some_and(|webtransport| webtransport.has_outbound())
    }

    pub fn has_pending_requests(&self) -> bool {
        !self.requests.is_empty()
    }

    fn append_body(&mut self, stream_id: u64, data: &[u8]) -> Result<(), SessionError> {
        let entry = self
            .requests
            .get_mut(&stream_id)
            .ok_or(SessionError::UnknownStream(stream_id))?;
        let total = entry
            .body
            .len()
            .checked_add(data.len())
            .ok_or(SessionError::BodyTooLarge)?;
        if u64::try_from(total).unwrap_or(u64::MAX) > self.limits.max_body_bytes {
            return Err(SessionError::BodyTooLarge);
        }
        entry.body.extend_from_slice(data);
        Ok(())
    }
    fn flush_streams(&mut self) {
        if let Some(stream_id) = self.control_id {
            let data = self.control.take_outbound();
            if !data.is_empty() {
                self.outbound.push_back(OutboundFrame {
                    stream_id,
                    data,
                    fin: false,
                });
            }
        }
        if let Some(stream_id) = self.encoder_id {
            let data = self.h3.qpack_mut().take_encoder_stream();
            if !data.is_empty() {
                self.outbound.push_back(OutboundFrame {
                    stream_id,
                    data,
                    fin: false,
                });
            }
        }
        if let Some(stream_id) = self.decoder_id {
            let data = self.h3.qpack_mut().take_decoder_stream();
            if !data.is_empty() {
                self.outbound.push_back(OutboundFrame {
                    stream_id,
                    data,
                    fin: false,
                });
            }
        }
    }
}

fn h3_limits(limits: &Limits) -> H3Limits {
    let defaults = H3Limits::default();
    H3Limits {
        max_request_body: usize::try_from(limits.max_body_bytes).unwrap_or(usize::MAX),
        max_header_block: limits.max_header_bytes.saturating_mul(2).max(1 << 14),
        ..defaults
    }
}

fn map_h3_error(error: Http3Error) -> SessionError {
    match error {
        Http3Error::BodyTooLarge { .. } => SessionError::BodyTooLarge,
        Http3Error::HeaderBlockTooLarge { .. } => SessionError::HeadersTooLarge,
        other => SessionError::Http3(other),
    }
}

fn prefixed_stream(
    stream_type: UniStreamType,
    mut payload: Vec<u8>,
) -> Result<Vec<u8>, SessionError> {
    let code = u8::try_from(stream_type.code())
        .map_err(|_| SessionError::Malformed("код типа потока не помещается в байт"))?;
    let mut data = Vec::with_capacity(payload.len() + 1);
    data.push(code);
    data.append(&mut payload);
    Ok(data)
}

fn decode_request(fields: &[Field], limits: &Limits) -> Result<RequestHead, SessionError> {
    check_header_limits(fields, limits)?;

    let mut method: Option<Method> = None;
    let mut target: Option<Bytes> = None;
    let mut scheme = false;
    let mut authority: Option<HeaderValue> = None;
    let mut headers = Headers::with_capacity(fields.len());
    let mut content_length: Option<u64> = None;
    let mut regular = false;

    for field in fields {
        let name = field.name.as_slice();
        if name.is_empty() {
            return Err(SessionError::Malformed("пустое имя поля"));
        }
        if name.first() == Some(&b':') {
            if regular {
                return Err(SessionError::Malformed(
                    "псевдозаголовок после обычного поля",
                ));
            }
            match name {
                b":method" => {
                    if method.is_some() {
                        return Err(SessionError::Malformed("повтор :method"));
                    }
                    method = Some(Method::parse(&field.value)?);
                }
                b":path" => {
                    if target.is_some() {
                        return Err(SessionError::Malformed("повтор :path"));
                    }
                    validate_target(&field.value)?;
                    target = Some(Bytes::copy_from_slice(&field.value));
                }
                b":scheme" => {
                    if scheme {
                        return Err(SessionError::Malformed("повтор :scheme"));
                    }
                    validate_target(&field.value)?;
                    scheme = true;
                }
                b":authority" => {
                    if authority.is_some() {
                        return Err(SessionError::Malformed("повтор :authority"));
                    }
                    authority = Some(HeaderValue::parse(&field.value)?);
                }
                _ => return Err(SessionError::Malformed("неизвестный псевдозаголовок")),
            }
            continue;
        }
        regular = true;
        if name.iter().any(u8::is_ascii_uppercase) {
            return Err(SessionError::Malformed("имя поля в верхнем регистре"));
        }
        if name.eq_ignore_ascii_case(b"te") {
            if !field.value.eq_ignore_ascii_case(b"trailers") {
                return Err(SessionError::Malformed("te без trailers"));
            }
            continue;
        }
        if is_connection_specific(name) {
            return Err(SessionError::Malformed("заголовок соединения"));
        }
        let header_name = HeaderName::parse(name)?;
        let value = HeaderValue::parse(&field.value)?;
        if header_name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(SessionError::Malformed("повтор content-length"));
            }
            let parsed = std::str::from_utf8(value.as_bytes())
                .ok()
                .and_then(|text| text.parse::<u64>().ok())
                .ok_or(SessionError::Malformed("некорректный content-length"))?;
            if parsed > limits.max_body_bytes {
                return Err(SessionError::BodyTooLarge);
            }
            content_length = Some(parsed);
        }
        headers.append(header_name, value);
    }

    let method = method.ok_or(SessionError::Malformed("нет :method"))?;
    let is_connect = matches!(method, Method::Connect);
    let target = if is_connect {
        if target.is_some() {
            return Err(SessionError::Malformed(":path у CONNECT"));
        }
        let authority = authority
            .as_ref()
            .ok_or(SessionError::Malformed("нет :authority"))?;
        validate_target(authority.as_bytes())?;
        Bytes::copy_from_slice(authority.as_bytes())
    } else {
        if !scheme {
            return Err(SessionError::Malformed("нет :scheme"));
        }
        if authority.is_none() {
            return Err(SessionError::Malformed("нет :authority"));
        }
        target.ok_or(SessionError::Malformed("нет :path"))?
    };
    if let Some(authority) = authority {
        if !headers.contains_str("host") {
            headers.append(HeaderName::from_static("host")?, authority);
        }
    }
    let body = match content_length {
        Some(length) => BodyKind::Fixed(length),
        None => BodyKind::None,
    };
    Ok(RequestHead {
        method,
        target,
        version: Version::Http11,
        headers,
        body,
    })
}

fn validate_trailers(fields: &[Field], limits: &Limits) -> Result<(), SessionError> {
    if fields.iter().any(|field| field.name.first() == Some(&b':')) {
        return Err(SessionError::Malformed("псевдозаголовок в трейлерах"));
    }
    check_header_limits(fields, limits)
}

fn check_header_limits(fields: &[Field], limits: &Limits) -> Result<(), SessionError> {
    if fields.len() > limits.max_header_count {
        return Err(SessionError::HeadersTooLarge);
    }
    let mut total = 0usize;
    for field in fields {
        total = total
            .saturating_add(field.name.len())
            .saturating_add(field.value.len());
    }
    if total > limits.max_header_bytes {
        return Err(SessionError::HeadersTooLarge);
    }
    Ok(())
}

fn validate_target(target: &[u8]) -> Result<(), SessionError> {
    if target.is_empty() || target.iter().any(|&byte| byte <= 0x20 || byte == 0x7f) {
        return Err(SessionError::Malformed("некорректный :path"));
    }
    Ok(())
}

fn response_fields(response: &Response, content_length: Option<usize>) -> Vec<Field> {
    fields_for(response.status, &response.headers, content_length)
}

fn fields_for(status: StatusCode, headers: &Headers, content_length: Option<usize>) -> Vec<Field> {
    let mut fields = Vec::with_capacity(headers.len() + 3);
    fields.push(Field::new(":status", status.as_u16().to_string()));
    if let Some(content_length) = content_length {
        fields.push(Field::new("content-length", content_length.to_string()));
    }
    let mut has_content_type = false;
    for (name, value) in headers.iter() {
        let name = name.as_bytes();
        if name.first() == Some(&b':')
            || is_connection_specific(name)
            || name.eq_ignore_ascii_case(b"content-length")
        {
            continue;
        }
        if name.eq_ignore_ascii_case(b"content-type") {
            has_content_type = true;
        }
        fields.push(Field::new(name, value.as_bytes()));
    }
    if !has_content_type {
        fields.push(Field::new("content-type", "application/octet-stream"));
    }
    fields
}

pub(crate) fn session_error_status(error: &SessionError) -> StatusCode {
    match error {
        SessionError::BodyTooLarge => StatusCode::CONTENT_TOO_LARGE,
        SessionError::HeadersTooLarge => StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE,
        SessionError::Http(HttpError::TooManyHeaders | HttpError::HeadTooLarge) => {
            StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE
        }
        SessionError::Http(HttpError::BodyTooLarge) => StatusCode::CONTENT_TOO_LARGE,
        _ => StatusCode::BAD_REQUEST,
    }
}

pub(crate) fn session_error_code(error: &SessionError) -> u64 {
    use silent_h3::application_error as code;
    match error {
        SessionError::Malformed(_)
        | SessionError::Http(_)
        | SessionError::HeadersTooLarge
        | SessionError::BodyTooLarge => code::H3_MESSAGE_ERROR,
        SessionError::Http3(error) => error.application_code(),
        SessionError::Qpack(silent_h3::Error::Blocked { .. }) => code::H3_GENERAL_PROTOCOL_ERROR,
        SessionError::Qpack(_) => code::QPACK_DECOMPRESSION_FAILED,
        SessionError::NotStarted
        | SessionError::AlreadyStarted
        | SessionError::UnknownStream(_)
        | SessionError::WebTransport(_)
        | SessionError::SessionLimit
        | SessionError::StreamLimit
        | SessionError::DatagramTooLarge => code::H3_GENERAL_PROTOCOL_ERROR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use silent_h3::{Decoder, Encoder};

    fn session(limits: Limits) -> Http3Session {
        let mut session = Http3Session::new(limits);
        session
            .start(ServerStreams {
                control: 3,
                qpack_encoder: 7,
                qpack_decoder: 11,
            })
            .expect("start");
        session
    }

    fn headers_bytes(encoder: &mut Encoder, stream_id: u64, fields: &[Field]) -> Vec<u8> {
        let block = encoder
            .encode_field_section(stream_id, fields)
            .expect("encode");
        frame_bytes(&Frame::new(FrameType::Headers, block))
    }

    fn frame_bytes(frame: &Frame) -> Vec<u8> {
        let mut bytes = Vec::new();
        frame.encode(&mut bytes).expect("frame");
        bytes
    }

    fn request_fields(method: &str, path: &str) -> Vec<Field> {
        vec![
            Field::new(":method", method),
            Field::new(":scheme", "https"),
            Field::new(":authority", "example.com"),
            Field::new(":path", path),
        ]
    }

    #[test]
    fn start_opens_control_and_qpack_streams() {
        let mut session = session(Limits::default());
        let mut frames = Vec::new();
        while let Some(frame) = session.poll_outbound() {
            frames.push(frame);
        }
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].stream_id, 3);
        assert_eq!(frames[0].data.first().copied(), Some(0x00));
        assert_eq!(frames[1].stream_id, 7);
        assert_eq!(frames[1].data.first().copied(), Some(0x02));
        assert_eq!(frames[2].stream_id, 11);
        assert_eq!(frames[2].data.first().copied(), Some(0x03));

        let mut control = ControlStream::new(H3Limits::default());
        let events = control.feed(&frames[0].data[1..]).expect("control feed");
        let settings = events
            .iter()
            .find_map(|event| match event {
                silent_h3::ControlEvent::Settings(settings) => Some(settings.clone()),
                _ => None,
            })
            .expect("settings");
        assert_eq!(settings.h3_datagram(), Some(true));
        assert_eq!(settings.enable_connect_protocol(), Some(true));
        assert_eq!(settings.qpack_max_table_capacity(), Some(0));
        assert_eq!(settings.wt_enabled(), None);
    }

    #[test]
    fn get_request_and_response() {
        let mut session = session(Limits::default());
        while session.poll_outbound().is_some() {}
        let mut encoder = Encoder::new(0);
        let fields = request_fields("GET", "/hello");
        let requests = session
            .feed_stream(0, &headers_bytes(&mut encoder, 0, &fields), true)
            .expect("feed");
        assert_eq!(requests.len(), 1);
        let request = &requests[0].request;
        assert_eq!(request.method(), &Method::Get);
        assert_eq!(request.path(), b"/hello");
        assert_eq!(request.head.version, Version::Http11);
        assert_eq!(
            request
                .head
                .headers
                .get_str("host")
                .map(|value| value.as_bytes()),
            Some(b"example.com".as_slice())
        );

        session
            .respond(0, &Response::text("hello"))
            .expect("respond");
        let frames: Vec<OutboundFrame> = std::iter::from_fn(|| session.poll_outbound()).collect();
        let response = frames
            .iter()
            .find(|frame| frame.stream_id == 0)
            .expect("response frames");
        assert!(response.fin);

        let mut offset = 0usize;
        let mut decoder = Decoder::new(0, 0);
        let mut status = None;
        let mut content_length = None;
        let mut content_type = None;
        let mut body = Vec::new();
        while offset < response.data.len() {
            let (frame, consumed) =
                Frame::decode(&response.data[offset..], 1 << 20).expect("decode frame");
            offset += consumed;
            match frame.frame_type {
                FrameType::Headers => {
                    let section = decoder
                        .decode_field_section(0, &frame.payload)
                        .expect("decode fields");
                    for field in section.fields {
                        match field.name.as_slice() {
                            b":status" => status = Some(field.value),
                            b"content-length" => content_length = Some(field.value),
                            b"content-type" => content_type = Some(field.value),
                            _ => {}
                        }
                    }
                }
                FrameType::Data => body.extend_from_slice(&frame.payload),
                other => panic!("неожиданный фрейм {other:?}"),
            }
        }
        assert_eq!(status.as_deref(), Some(b"200".as_slice()));
        assert_eq!(content_length.as_deref(), Some(b"5".as_slice()));
        assert_eq!(
            content_type.as_deref(),
            Some(b"text/plain; charset=utf-8".as_slice())
        );
        assert_eq!(body, b"hello");
    }

    #[test]
    fn stream_response_sends_headers_then_data() {
        let mut session = session(Limits::default());
        while session.poll_outbound().is_some() {}
        let mut encoder = Encoder::new(0);
        let fields = request_fields("GET", "/stream");
        session
            .feed_stream(0, &headers_bytes(&mut encoder, 0, &fields), true)
            .expect("feed");
        let mut headers = Headers::new();
        headers
            .append_static("content-type", "text/event-stream")
            .expect("header");
        session
            .respond_stream(0, StatusCode::OK, &headers)
            .expect("respond");
        let head = std::iter::from_fn(|| session.poll_outbound())
            .find(|frame| frame.stream_id == 0)
            .expect("headers frame");
        assert!(!head.fin);

        let mut decoder = Decoder::new(0, 0);
        let (frame, consumed) = Frame::decode(&head.data, 1 << 20).expect("decode");
        assert_eq!(consumed, head.data.len());
        assert_eq!(frame.frame_type, FrameType::Headers);
        let section = decoder
            .decode_field_section(0, &frame.payload)
            .expect("fields");
        assert!(section
            .fields
            .iter()
            .any(|field| field.name.as_slice() == b":status" && field.value == b"200"));
        assert!(section
            .fields
            .iter()
            .any(|field| field.name.as_slice() == b"content-type"
                && field.value == b"text/event-stream"));
        assert!(!section
            .fields
            .iter()
            .any(|field| field.name.as_slice() == b"content-length"));

        session.send_stream_data(0, b"hello", false).expect("data");
        let data = std::iter::from_fn(|| session.poll_outbound())
            .find(|frame| frame.stream_id == 0)
            .expect("data frame");
        assert!(!data.fin);
        let (frame, _) = Frame::decode(&data.data, 1 << 20).expect("decode data");
        assert_eq!(frame.frame_type, FrameType::Data);
        assert_eq!(frame.payload, b"hello");

        session.send_stream_data(0, &[], true).expect("finish");
        let fin = std::iter::from_fn(|| session.poll_outbound())
            .find(|frame| frame.stream_id == 0)
            .expect("fin frame");
        assert!(fin.fin);
        assert!(fin.data.is_empty());
    }

    #[test]
    fn post_request_collects_body() {
        let mut session = session(Limits::default());
        while session.poll_outbound().is_some() {}
        let mut encoder = Encoder::new(0);
        let fields = request_fields("POST", "/echo");
        let mut payload = headers_bytes(&mut encoder, 4, &fields);
        payload.extend_from_slice(&frame_bytes(&Frame::new(FrameType::Data, b"payload")));
        let requests = session.feed_stream(4, &payload, true).expect("feed");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].request.body.as_ref(), b"payload");
        assert_eq!(requests[0].request.method(), &Method::Post);
    }

    #[test]
    fn not_found_response_reports_status_and_body() {
        let mut session = session(Limits::default());
        while session.poll_outbound().is_some() {}
        let mut encoder = Encoder::new(0);
        let fields = request_fields("GET", "/missing");
        session
            .feed_stream(8, &headers_bytes(&mut encoder, 8, &fields), true)
            .expect("feed");
        session.respond(8, &Response::not_found()).expect("respond");

        let frames: Vec<OutboundFrame> = std::iter::from_fn(|| session.poll_outbound()).collect();
        let response = frames
            .iter()
            .find(|frame| frame.stream_id == 8)
            .expect("response frames");
        let mut offset = 0usize;
        let mut decoder = Decoder::new(0, 0);
        let mut status = None;
        let mut body = Vec::new();
        while offset < response.data.len() {
            let (frame, consumed) =
                Frame::decode(&response.data[offset..], 1 << 20).expect("decode frame");
            offset += consumed;
            match frame.frame_type {
                FrameType::Headers => {
                    let section = decoder
                        .decode_field_section(8, &frame.payload)
                        .expect("decode fields");
                    for field in section.fields {
                        if field.name.as_slice() == b":status" {
                            status = Some(field.value);
                        }
                    }
                }
                FrameType::Data => body.extend_from_slice(&frame.payload),
                other => panic!("неожиданный фрейм {other:?}"),
            }
        }
        assert_eq!(status.as_deref(), Some(b"404".as_slice()));
        assert_eq!(body, b"not found");
    }

    #[test]
    fn head_response_has_no_body() {
        let mut session = session(Limits::default());
        while session.poll_outbound().is_some() {}
        let mut encoder = Encoder::new(0);
        let fields = request_fields("HEAD", "/hello");
        session
            .feed_stream(12, &headers_bytes(&mut encoder, 12, &fields), true)
            .expect("feed");
        session
            .respond(12, &Response::text("hello"))
            .expect("respond");
        let frames: Vec<OutboundFrame> = std::iter::from_fn(|| session.poll_outbound()).collect();
        let response = frames
            .iter()
            .find(|frame| frame.stream_id == 12)
            .expect("response frames");
        let mut offset = 0usize;
        let mut saw_data = false;
        while offset < response.data.len() {
            let (frame, consumed) =
                Frame::decode(&response.data[offset..], 1 << 20).expect("decode frame");
            offset += consumed;
            if frame.frame_type == FrameType::Data {
                saw_data = true;
            }
        }
        assert!(!saw_data);
    }

    #[test]
    fn body_limit_is_enforced() {
        let limits = Limits {
            max_body_bytes: 2,
            ..Limits::default()
        };
        let mut session = session(limits);
        while session.poll_outbound().is_some() {}
        let mut encoder = Encoder::new(0);
        let fields = request_fields("POST", "/upload");
        let mut payload = headers_bytes(&mut encoder, 0, &fields);
        payload.extend_from_slice(&frame_bytes(&Frame::new(FrameType::Data, b"abc")));
        let error = session
            .feed_stream(0, &payload, true)
            .expect_err("body limit");
        assert_eq!(error, SessionError::BodyTooLarge);
    }

    #[test]
    fn header_limit_is_enforced() {
        let limits = Limits {
            max_header_count: 2,
            ..Limits::default()
        };
        let mut session = session(limits);
        while session.poll_outbound().is_some() {}
        let mut encoder = Encoder::new(0);
        let fields = request_fields("GET", "/");
        let error = session
            .feed_stream(0, &headers_bytes(&mut encoder, 0, &fields), true)
            .expect_err("header limit");
        assert_eq!(error, SessionError::HeadersTooLarge);
    }

    #[test]
    fn malformed_request_is_rejected() {
        let mut session = session(Limits::default());
        while session.poll_outbound().is_some() {}
        let mut encoder = Encoder::new(0);
        let fields = vec![Field::new(":method", "GET"), Field::new(":scheme", "https")];
        let error = session
            .feed_stream(0, &headers_bytes(&mut encoder, 0, &fields), true)
            .expect_err("missing path");
        assert_eq!(error, SessionError::Malformed("нет :authority"));
    }

    #[test]
    fn te_is_accepted_only_with_trailers() {
        let mut acceptor = session(Limits::default());
        while acceptor.poll_outbound().is_some() {}
        let mut encoder = Encoder::new(0);
        let mut fields = request_fields("GET", "/");
        fields.push(Field::new("te", "trailers"));
        let requests = acceptor
            .feed_stream(0, &headers_bytes(&mut encoder, 0, &fields), true)
            .expect("te trailers");
        assert_eq!(requests.len(), 1);

        let mut rejector = session(Limits::default());
        while rejector.poll_outbound().is_some() {}
        let mut encoder = Encoder::new(0);
        let mut fields = request_fields("GET", "/");
        fields.push(Field::new("te", "gzip"));
        let error = rejector
            .feed_stream(4, &headers_bytes(&mut encoder, 4, &fields), true)
            .expect_err("te gzip");
        assert_eq!(error, SessionError::Malformed("te без trailers"));
    }

    #[test]
    fn authority_is_required_for_non_connect_requests() {
        let mut session = session(Limits::default());
        while session.poll_outbound().is_some() {}
        let mut encoder = Encoder::new(0);
        let fields = vec![
            Field::new(":method", "GET"),
            Field::new(":scheme", "https"),
            Field::new(":path", "/"),
        ];
        let error = session
            .feed_stream(0, &headers_bytes(&mut encoder, 0, &fields), true)
            .expect_err("missing authority");
        assert_eq!(error, SessionError::Malformed("нет :authority"));
    }

    #[test]
    fn session_errors_map_to_application_codes() {
        use silent_h3::application_error as code;
        assert_eq!(
            session_error_code(&SessionError::Malformed("x")),
            code::H3_MESSAGE_ERROR
        );
        assert_eq!(
            session_error_code(&SessionError::Http3(Http3Error::ClosedCriticalStream)),
            code::H3_CLOSED_CRITICAL_STREAM
        );
        assert_eq!(
            session_error_code(&SessionError::Http3(Http3Error::MissingSettings)),
            code::H3_MISSING_SETTINGS
        );
        assert_eq!(
            session_error_code(&SessionError::Http3(Http3Error::QpackDecompression(
                silent_h3::Error::ZeroIncrement
            ))),
            code::QPACK_DECOMPRESSION_FAILED
        );
        assert_eq!(
            session_error_code(&SessionError::Http3(Http3Error::QpackEncoderStream(
                silent_h3::Error::ZeroIncrement
            ))),
            code::QPACK_ENCODER_STREAM_ERROR
        );
        assert_eq!(
            session_error_code(&SessionError::Http3(Http3Error::QpackDecoderStream(
                silent_h3::Error::ZeroIncrement
            ))),
            code::QPACK_DECODER_STREAM_ERROR
        );
    }

    #[test]
    fn goaway_is_emitted_on_control_stream() {
        let mut session = session(Limits::default());
        let mut payload = Vec::new();
        while let Some(frame) = session.poll_outbound() {
            if frame.stream_id == 3 {
                payload.extend_from_slice(&frame.data);
            }
        }
        session.send_goaway(0).expect("goaway");
        let frame = session.poll_outbound().expect("goaway frame");
        assert_eq!(frame.stream_id, 3);
        payload.extend_from_slice(&frame.data);
        assert_eq!(payload.first().copied(), Some(0x00));
        let mut control = ControlStream::new(H3Limits::default());
        control.feed(&payload[1..]).expect("feed");
        assert_eq!(control.goaway(), Some(0));
    }
}
