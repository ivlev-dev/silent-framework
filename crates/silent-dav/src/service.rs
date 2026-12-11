use crate::backend::{DavBackend, LockHandle, LockRequest, LockTokens};
use crate::depth::Depth;
use crate::error::{DavError, Result};
use crate::if_header::{IfCondition, IfHeader, IfItem};
use crate::limits::Limits;
use crate::lock::parse_lockinfo;
use crate::method::DavMethod;
use crate::multistatus::{DavProperty, MultiStatus, MultiStatusResponse, PropValue, Status};
use crate::name::PropertyName;
use crate::path::DavPath;
use crate::propfind::{parse_propfind, PropFind, PropFindKind};
use crate::proppatch::{parse_proppatch, PatchOp, PropPatch, PropertyPatch};

const DAV_CLASS: &str = "1,2";
const CONTENT_TYPE_XML: &str = "application/xml; charset=utf-8";
const ALLOW: &str =
    "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, PROPFIND, PROPPATCH, COPY, MOVE, LOCK, UNLOCK";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DavRequest {
    pub method: DavMethod,
    pub path: DavPath,
    pub depth: Option<Depth>,
    pub overwrite: Option<bool>,
    pub destination: Option<DavPath>,
    pub if_header: Option<IfHeader>,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
    pub timeout: Option<u64>,
}

impl Default for DavRequest {
    fn default() -> Self {
        Self::new(DavMethod::Options, DavPath::root())
    }
}

impl DavRequest {
    pub fn new(method: DavMethod, path: DavPath) -> Self {
        Self {
            method,
            path,
            depth: None,
            overwrite: None,
            destination: None,
            if_header: None,
            content_type: None,
            body: Vec::new(),
            timeout: None,
        }
    }

    pub fn with_depth(mut self, depth: Depth) -> Self {
        self.depth = Some(depth);
        self
    }

    pub fn with_overwrite(mut self, overwrite: bool) -> Self {
        self.overwrite = Some(overwrite);
        self
    }

    pub fn with_destination(mut self, destination: DavPath) -> Self {
        self.destination = Some(destination);
        self
    }

    pub fn with_if_header(mut self, if_header: IfHeader) -> Self {
        self.if_header = Some(if_header);
        self
    }

    pub fn with_content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }

    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    pub fn with_timeout(mut self, timeout: u64) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DavResponse {
    pub status: Status,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl DavResponse {
    pub fn new(status: Status) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn add_header(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.headers.push((name.into(), value.into()));
    }

    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, Clone)]
pub struct DavService<B: DavBackend> {
    backend: B,
    limits: Limits,
}

impl<B: DavBackend> DavService<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            limits: Limits::default(),
        }
    }

    pub fn with_limits(backend: B, limits: Limits) -> Self {
        Self { backend, limits }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn into_backend(self) -> B {
        self.backend
    }

    pub fn handle(&mut self, request: DavRequest) -> DavResponse {
        if !matches!(
            request.method,
            DavMethod::Options | DavMethod::Lock | DavMethod::Unlock
        ) {
            if let Some(if_header) = &request.if_header {
                if !self.if_satisfied(&request.path, if_header) {
                    return error_response(&DavError::PreconditionFailed);
                }
            }
        }

        match request.method {
            DavMethod::Options => self.options(),
            DavMethod::Get => self.get(&request, false),
            DavMethod::Head => self.get(&request, true),
            DavMethod::Put => self.put(&request),
            DavMethod::Delete => self.delete(&request),
            DavMethod::MkCol => self.mkcol(&request),
            DavMethod::PropFind => self.propfind(&request),
            DavMethod::PropPatch => self.proppatch(&request),
            DavMethod::Copy => self.copy_or_move(&request, false),
            DavMethod::Move => self.copy_or_move(&request, true),
            DavMethod::Lock => self.lock(&request),
            DavMethod::Unlock => self.unlock(&request),
        }
    }

    pub fn handle_named(&mut self, method: &str, request: DavRequest) -> DavResponse {
        match DavMethod::parse(method) {
            Ok(parsed) => {
                let mut request = request;
                request.method = parsed;
                self.handle(request)
            }
            Err(error) => error_response(&error),
        }
    }

    pub fn handle_method(&mut self, method: &str, request: DavRequest) -> DavResponse {
        self.handle_named(method, request)
    }

    fn options(&self) -> DavResponse {
        DavResponse::new(Status::ok())
            .with_header("DAV", DAV_CLASS)
            .with_header("Allow", ALLOW)
            .with_header("Content-Length", "0")
    }

    fn get(&self, request: &DavRequest, head: bool) -> DavResponse {
        let stat = match self.backend.stat(&request.path) {
            Ok(stat) => stat,
            Err(error) => return error_response(&error),
        };
        if stat.is_collection {
            return error_response(&DavError::MethodNotAllowed);
        }
        let body = match self.backend.get(&request.path) {
            Ok(body) => body,
            Err(error) => return error_response(&error),
        };
        let response = DavResponse::new(Status::ok())
            .with_header("Content-Type", self.content_type(&request.path))
            .with_header("Content-Length", stat.content_length.to_string())
            .with_header("ETag", stat.etag)
            .with_header("Last-Modified", format_http_date(stat.last_modified));
        if head {
            response
        } else {
            response.with_body(body)
        }
    }

    fn content_type(&self, path: &DavPath) -> String {
        if let Ok(properties) = self.backend.live_properties(path) {
            for property in properties {
                if property.name().is_dav_named("getcontenttype") {
                    if let PropValue::Text(value) = property.value() {
                        if !value.is_empty() {
                            return value.clone();
                        }
                    }
                }
            }
        }
        guess_content_type(path).to_string()
    }

    fn put(&mut self, request: &DavRequest) -> DavResponse {
        let tokens = tokens_from_if(&request.if_header);
        match self.backend.put(&request.path, &request.body, &tokens) {
            Ok(outcome) => {
                let status = if outcome.created {
                    Status::created()
                } else {
                    Status::no_content()
                };
                DavResponse::new(status).with_header("ETag", outcome.stat.etag)
            }
            Err(error) => error_response(&error),
        }
    }

    fn delete(&mut self, request: &DavRequest) -> DavResponse {
        let depth = request.depth.unwrap_or(Depth::Infinity);
        let tokens = tokens_from_if(&request.if_header);
        match self.backend.delete(&request.path, depth, &tokens) {
            Ok(()) => DavResponse::new(Status::no_content()),
            Err(error) => error_response(&error),
        }
    }

    fn mkcol(&mut self, request: &DavRequest) -> DavResponse {
        let tokens = tokens_from_if(&request.if_header);
        match self.backend.mkcol(&request.path, &tokens) {
            Ok(()) => DavResponse::new(Status::created()),
            Err(error) => error_response(&error),
        }
    }

    fn propfind(&mut self, request: &DavRequest) -> DavResponse {
        let propfind = match parse_propfind(&request.body, self.limits) {
            Ok(propfind) => propfind,
            Err(error) => return error_response(&error),
        };
        let depth = request.depth.unwrap_or(Depth::Infinity);
        let stats = match self.backend.list(&request.path, depth) {
            Ok(stats) => stats,
            Err(error) => return error_response(&error),
        };
        let mut multistatus = MultiStatus::new();
        for stat in stats {
            match self.propfind_resource(&stat.path, &propfind) {
                Ok(response) => multistatus.add(response),
                Err(error) => return error_response(&error),
            }
        }
        xml_response(Status::multi_status(), &multistatus)
    }

    fn propfind_resource(
        &self,
        path: &DavPath,
        propfind: &PropFind,
    ) -> Result<MultiStatusResponse> {
        let live = self.backend.live_properties(path)?;
        let dead = self.backend.get_dead_properties(path)?;
        let mut response = MultiStatusResponse::new(path.as_str())?;
        match &propfind.kind {
            PropFindKind::AllProp { include } => {
                let mut properties = live.clone();
                for property in dead.iter().cloned() {
                    if !properties
                        .iter()
                        .any(|existing| existing.name() == property.name())
                    {
                        properties.push(property);
                    }
                }
                for property in &properties {
                    response.add_property(Status::ok(), property.clone());
                }
                for name in include {
                    if properties.iter().any(|property| property.name() == name) {
                        continue;
                    }
                    match self.backend.get_dead_property(path, name)? {
                        Some(value) => {
                            response
                                .add_property(Status::ok(), DavProperty::new(name.clone(), value));
                        }
                        None => {
                            response.add_property(
                                Status::not_found(),
                                DavProperty::empty(name.clone()),
                            );
                        }
                    }
                }
            }
            PropFindKind::PropName => {
                for property in live.iter().chain(dead.iter()) {
                    response
                        .add_property(Status::ok(), DavProperty::empty(property.name().clone()));
                }
            }
            PropFindKind::Prop { properties } => {
                for name in properties {
                    match find_property(&live, &dead, name) {
                        Some(property) => {
                            response.add_property(Status::ok(), property.clone());
                        }
                        None => {
                            response.add_property(
                                Status::not_found(),
                                DavProperty::empty(name.clone()),
                            );
                        }
                    }
                }
            }
        }
        Ok(response)
    }

    fn proppatch(&mut self, request: &DavRequest) -> DavResponse {
        let patch = match parse_proppatch(&request.body, self.limits) {
            Ok(patch) => patch,
            Err(error) => return error_response(&error),
        };
        let tokens = tokens_from_if(&request.if_header);
        if let Err(error) = self.backend.stat(&request.path) {
            return error_response(&error);
        }
        if let Err(error) = self.backend.check_lock(&request.path, &tokens) {
            return error_response(&error);
        }
        let mut originals = Vec::with_capacity(patch.properties.len());
        for operation in &patch.properties {
            match self
                .backend
                .get_dead_property(&request.path, &operation.name)
            {
                Ok(value) => originals.push(value),
                Err(error) => return error_response(&error),
            }
        }
        for (index, operation) in patch.properties.iter().enumerate() {
            let result = match &operation.operation {
                PatchOp::Set { value } => self.backend.set_dead_property(
                    &request.path,
                    operation.name.clone(),
                    PropValue::Text(value.clone()),
                    &tokens,
                ),
                PatchOp::Remove => self
                    .backend
                    .remove_dead_property(&request.path, &operation.name, &tokens)
                    .map(|_| ()),
            };
            if let Err(error) = result {
                self.rollback(
                    &request.path,
                    &patch.properties[..index],
                    &originals[..index],
                    &tokens,
                );
                return proppatch_failure(&request.path, &patch, index, &error);
            }
        }
        let mut multistatus = MultiStatus::new();
        let mut response = match MultiStatusResponse::new(request.path.as_str()) {
            Ok(response) => response,
            Err(error) => return error_response(&error),
        };
        for operation in &patch.properties {
            response.add_property(Status::ok(), DavProperty::empty(operation.name.clone()));
        }
        multistatus.add(response);
        xml_response(Status::multi_status(), &multistatus)
    }

    fn rollback(
        &mut self,
        path: &DavPath,
        operations: &[PropertyPatch],
        originals: &[Option<PropValue>],
        tokens: &LockTokens,
    ) {
        for (operation, original) in operations.iter().zip(originals.iter()).rev() {
            match original {
                Some(value) => {
                    let _ = self.backend.set_dead_property(
                        path,
                        operation.name.clone(),
                        value.clone(),
                        tokens,
                    );
                }
                None => {
                    let _ = self
                        .backend
                        .remove_dead_property(path, &operation.name, tokens);
                }
            }
        }
    }

    fn copy_or_move(&mut self, request: &DavRequest, is_move: bool) -> DavResponse {
        let Some(destination) = request.destination.as_ref() else {
            return DavResponse::new(Status::bad_gateway());
        };
        let depth = request.depth.unwrap_or(Depth::Infinity);
        let overwrite = request.overwrite.unwrap_or(true);
        let tokens = tokens_from_if(&request.if_header);
        let outcome = if is_move {
            self.backend
                .move_resource(&request.path, destination, depth, overwrite, &tokens)
        } else {
            self.backend
                .copy(&request.path, destination, depth, overwrite, &tokens)
        };
        match outcome {
            Ok(outcome) => {
                let status = if outcome.overwritten {
                    Status::no_content()
                } else {
                    Status::created()
                };
                DavResponse::new(status).with_header("Location", destination.as_str())
            }
            Err(error) => error_response(&error),
        }
    }

    fn lock(&mut self, request: &DavRequest) -> DavResponse {
        let tokens = tokens_from_if(&request.if_header);
        if request.body.iter().all(u8::is_ascii_whitespace) {
            let token = match self.primary_token(&request.path, &tokens) {
                Some(token) => token,
                None => return error_response(&DavError::MissingLockScope),
            };
            return match self
                .backend
                .refresh_lock(&request.path, &token, request.timeout)
            {
                Ok(handle) => lock_response(Status::ok(), &handle),
                Err(error) => error_response(&error),
            };
        }
        let info = match parse_lockinfo(&request.body, self.limits) {
            Ok(info) => info,
            Err(error) => return error_response(&error),
        };
        let mut lock_request = LockRequest::from_lock_info(&info);
        if let Some(depth) = request.depth {
            lock_request.depth = depth;
        }
        if let Some(timeout) = request.timeout {
            lock_request = lock_request.with_timeout(timeout);
        }
        let existed = self.backend.exists(&request.path);
        let status = if existed {
            Status::ok()
        } else {
            match self.backend.put(&request.path, &[], &tokens) {
                Ok(_) => Status::created(),
                Err(error) => return error_response(&error),
            }
        };
        match self.backend.lock(&request.path, &lock_request) {
            Ok(handle) => lock_response(status, &handle),
            Err(error) => {
                if !existed {
                    let _ = self.backend.delete(&request.path, Depth::Zero, &tokens);
                }
                error_response(&error)
            }
        }
    }

    fn unlock(&mut self, request: &DavRequest) -> DavResponse {
        let tokens = tokens_from_if(&request.if_header);
        let token = match self.primary_token(&request.path, &tokens) {
            Some(token) => token,
            None => return error_response(&DavError::InvalidLockToken),
        };
        match self.backend.unlock(&request.path, &token) {
            Ok(()) => DavResponse::new(Status::no_content()),
            Err(error) => error_response(&error),
        }
    }

    fn primary_token(&self, path: &DavPath, tokens: &LockTokens) -> Option<String> {
        if let Ok(locks) = self.backend.locks(path) {
            for lock in locks {
                if tokens.contains(&lock.token) {
                    return Some(lock.token);
                }
            }
        }
        tokens.as_slice().first().cloned()
    }

    fn if_satisfied(&self, request_path: &DavPath, if_header: &IfHeader) -> bool {
        if_header.lists.iter().any(|list| {
            let path = list
                .resource
                .as_ref()
                .and_then(|tag| parse_resource_tag(tag.as_str()))
                .unwrap_or_else(|| request_path.clone());
            conditions_satisfied(&self.backend, &path, &list.conditions)
        })
    }
}

fn error_response(error: &DavError) -> DavResponse {
    let status = error.status().unwrap_or_else(Status::bad_request);
    let mut response = DavResponse::new(status);
    if response.status.code() == 405 {
        response.add_header("Allow", ALLOW);
    }
    response
}

fn xml_response(status: Status, multistatus: &MultiStatus) -> DavResponse {
    let body = multistatus.to_bytes();
    DavResponse::new(status)
        .with_header("Content-Type", CONTENT_TYPE_XML)
        .with_header("Content-Length", body.len().to_string())
        .with_body(body)
}

fn lock_response(status: Status, handle: &LockHandle) -> DavResponse {
    let discovery = match handle.to_lock_discovery() {
        Ok(discovery) => discovery,
        Err(error) => return error_response(&error),
    };
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:prop xmlns:D=\"DAV:\">{}</D:prop>",
        discovery.to_xml()
    );
    DavResponse::new(status)
        .with_header("Content-Type", CONTENT_TYPE_XML)
        .with_header("Content-Length", body.len().to_string())
        .with_header("Lock-Token", format!("<{}>", handle.token))
        .with_body(body.into_bytes())
}

fn tokens_from_if(if_header: &Option<IfHeader>) -> LockTokens {
    let mut tokens = LockTokens::new();
    if let Some(if_header) = if_header {
        for list in &if_header.lists {
            for condition in &list.conditions {
                if condition.negated {
                    continue;
                }
                if let IfItem::StateToken(token) = &condition.item {
                    tokens.add(token);
                }
            }
        }
    }
    tokens
}

fn conditions_satisfied(
    backend: &impl DavBackend,
    path: &DavPath,
    conditions: &[IfCondition],
) -> bool {
    for condition in conditions {
        let IfItem::EntityTag(tag) = &condition.item else {
            continue;
        };
        let matched = backend
            .stat(path)
            .map(|stat| stat.etag.trim_matches('"') == tag.value)
            .unwrap_or(false);
        if matched == condition.negated {
            return false;
        }
    }
    true
}

fn parse_resource_tag(value: &str) -> Option<DavPath> {
    if value.starts_with('/') {
        return DavPath::parse(value).ok();
    }
    let (_, rest) = value.split_once("://")?;
    let path = match rest.find('/') {
        Some(index) => rest.get(index..)?,
        None => "/",
    };
    DavPath::parse(path).ok()
}

fn find_property<'a>(
    live: &'a [DavProperty],
    dead: &'a [DavProperty],
    name: &PropertyName,
) -> Option<&'a DavProperty> {
    live.iter()
        .chain(dead.iter())
        .find(|property| property.name() == name)
}

fn proppatch_failure(
    path: &DavPath,
    patch: &PropPatch,
    failed: usize,
    error: &DavError,
) -> DavResponse {
    let failure = proppatch_status(error);
    let mut response = match MultiStatusResponse::new(path.as_str()) {
        Ok(response) => response,
        Err(error) => return error_response(&error),
    };
    for (index, operation) in patch.properties.iter().enumerate() {
        let status = if index == failed {
            failure.clone()
        } else {
            Status::failed_dependency()
        };
        response.add_property(status, DavProperty::empty(operation.name.clone()));
    }
    let mut multistatus = MultiStatus::new();
    multistatus.add(response);
    xml_response(Status::multi_status(), &multistatus)
}

fn proppatch_status(error: &DavError) -> Status {
    match error {
        DavError::ValueTooLarge
        | DavError::ResourceTooLarge
        | DavError::TooManyDeadProperties
        | DavError::TooManyResources
        | DavError::StorageFull
        | DavError::TooManyLocks => Status::insufficient_storage(),
        other => other.status().unwrap_or_else(Status::insufficient_storage),
    }
}

fn guess_content_type(path: &DavPath) -> &'static str {
    let Some(name) = path.name() else {
        return "application/octet-stream";
    };
    let Some((_, extension)) = name.rsplit_once('.') else {
        return "application/octet-stream";
    };
    if extension.eq_ignore_ascii_case("txt") {
        "text/plain; charset=utf-8"
    } else if extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm") {
        "text/html; charset=utf-8"
    } else if extension.eq_ignore_ascii_case("xml") {
        "application/xml; charset=utf-8"
    } else if extension.eq_ignore_ascii_case("json") {
        "application/json"
    } else if extension.eq_ignore_ascii_case("css") {
        "text/css; charset=utf-8"
    } else if extension.eq_ignore_ascii_case("js") {
        "text/javascript; charset=utf-8"
    } else if extension.eq_ignore_ascii_case("png") {
        "image/png"
    } else if extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg") {
        "image/jpeg"
    } else if extension.eq_ignore_ascii_case("gif") {
        "image/gif"
    } else if extension.eq_ignore_ascii_case("pdf") {
        "application/pdf"
    } else {
        "application/octet-stream"
    }
}

fn format_http_date(seconds: u64) -> String {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = seconds / 86_400;
    let remainder = seconds % 86_400;
    let hour = remainder / 3_600;
    let minute = (remainder % 3_600) / 60;
    let second = remainder % 60;
    let (year, month, day) = civil_from_days(days);
    let weekday = WEEKDAYS[((days + 4) % 7) as usize];
    let month_name = MONTHS[(month - 1) as usize];
    format!("{weekday}, {day:02} {month_name} {year:04} {hour:02}:{minute:02}:{second:02} GMT")
}

fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}
