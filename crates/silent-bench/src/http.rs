pub const RESPONSE: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 5\r\nconnection: keep-alive\r\n\r\nhello";

pub const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nhost: localhost\r\nconnection: keep-alive\r\n\r\n";

pub const MAX_HEADER_SIZE: usize = 16 * 1024;

pub fn header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

pub fn content_length(head: &[u8]) -> Option<usize> {
    for line in head.split(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(colon) = line.iter().position(|&byte| byte == b':') else {
            continue;
        };
        let (name, value) = (&line[..colon], line[colon + 1..].trim_ascii());
        if name.eq_ignore_ascii_case(b"content-length") {
            return std::str::from_utf8(value).ok()?.parse().ok();
        }
    }
    None
}

pub fn is_ok_status(head: &[u8]) -> bool {
    head.starts_with(b"HTTP/1.1 200") || head.starts_with(b"HTTP/1.0 200")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_header_end() {
        assert_eq!(header_end(b"GET / HTTP/1.1\r\n\r\n"), Some(18));
        assert_eq!(header_end(b"GET / HTTP/1.1\r\n"), None);
    }

    #[test]
    fn parses_content_length_case_insensitively() {
        let head = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n";
        assert_eq!(content_length(head), Some(5));
    }

    #[test]
    fn rejects_missing_content_length() {
        let head = b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\n\r\n";
        assert_eq!(content_length(head), None);
    }

    #[test]
    fn response_is_hello_world() {
        let end = header_end(RESPONSE).expect("response must have headers");
        assert_eq!(content_length(&RESPONSE[..end]), Some(5));
        assert_eq!(&RESPONSE[end..], b"hello");
        assert!(is_ok_status(RESPONSE));
    }
}
