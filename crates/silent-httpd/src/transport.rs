use std::io;

use bytes::BufMut;
use silent_io::{Shutdown, TcpStream};
use silent_tls::{ReadOutcome, TlsSession};

pub trait Transport {
    async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;

    fn try_read_buf_limited<B: BufMut>(
        &mut self,
        _buffer: &mut B,
        _limit: usize,
    ) -> io::Result<Option<usize>> {
        Ok(None)
    }

    async fn read_buf_limited<B: BufMut>(
        &mut self,
        buffer: &mut B,
        limit: usize,
    ) -> io::Result<usize> {
        let mut scratch = [0u8; 4096];
        let take = limit.min(scratch.len()).min(buffer.remaining_mut());
        if take == 0 {
            return Ok(0);
        }
        let read = self.read(&mut scratch[..take]).await?;
        buffer.put_slice(&scratch[..read]);
        Ok(read)
    }

    fn try_write_all(&mut self, _data: &[u8]) -> io::Result<Option<usize>> {
        Ok(None)
    }

    fn try_write_all_vectored(&mut self, _parts: &[&[u8]]) -> io::Result<Option<usize>> {
        Ok(None)
    }

    async fn write_all(&mut self, data: &[u8]) -> io::Result<()>;

    async fn write_vectored_all(&mut self, parts: &[&[u8]]) -> io::Result<()> {
        for part in parts {
            self.write_all(part).await?;
        }
        Ok(())
    }

    async fn shutdown(&mut self) -> io::Result<()>;
}

#[derive(Debug)]
pub struct TcpTransport {
    stream: TcpStream,
}

impl TcpTransport {
    pub fn new(stream: TcpStream) -> Self {
        Self { stream }
    }

    pub fn stream(&self) -> &TcpStream {
        &self.stream
    }
}

impl Transport for TcpTransport {
    async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.read(buf).await.map_err(io::Error::other)
    }

    fn try_read_buf_limited<B: BufMut>(
        &mut self,
        buffer: &mut B,
        limit: usize,
    ) -> io::Result<Option<usize>> {
        self.stream
            .try_read_buf_limited(buffer, limit)
            .map_err(io::Error::other)
    }

    async fn read_buf_limited<B: BufMut>(
        &mut self,
        buffer: &mut B,
        limit: usize,
    ) -> io::Result<usize> {
        self.stream
            .read_buf_limited(buffer, limit)
            .await
            .map_err(io::Error::other)
    }

    async fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.stream.write_all(data).await.map_err(io::Error::other)
    }

    fn try_write_all(&mut self, data: &[u8]) -> io::Result<Option<usize>> {
        self.stream.try_write_all(data).map_err(io::Error::other)
    }

    fn try_write_all_vectored(&mut self, parts: &[&[u8]]) -> io::Result<Option<usize>> {
        self.stream
            .try_write_all_vectored(parts)
            .map_err(io::Error::other)
    }

    async fn write_vectored_all(&mut self, parts: &[&[u8]]) -> io::Result<()> {
        self.stream
            .write_all_vectored(parts)
            .await
            .map_err(io::Error::other)
    }

    async fn shutdown(&mut self) -> io::Result<()> {
        self.stream
            .shutdown(Shutdown::Both)
            .await
            .map_err(io::Error::other)
    }
}

pub struct TlsStream<T> {
    inner: T,
    session: TlsSession,
    scratch: Vec<u8>,
}

impl<T: Transport> TlsStream<T> {
    pub async fn handshake(inner: T, session: TlsSession) -> io::Result<Self> {
        let mut stream = Self {
            inner,
            session,
            scratch: vec![0; 16 * 1024],
        };
        stream.flush_tls().await?;
        while stream.session.is_handshaking() {
            if stream.session.has_output() {
                stream.flush_tls().await?;
            }
            let read = stream.inner.read(&mut stream.scratch).await?;
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "TLS handshake прерван EOF",
                ));
            }
            stream
                .session
                .feed(&stream.scratch[..read])
                .map_err(io::Error::other)?;
            stream.flush_tls().await?;
        }
        Ok(stream)
    }

    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        self.session.alpn_protocol()
    }

    pub fn server_name(&self) -> Option<&str> {
        self.session.server_name()
    }

    async fn flush_tls(&mut self) -> io::Result<()> {
        loop {
            let output = self.session.take_output();
            if output.is_empty() {
                break;
            }
            self.inner.write_all(&output).await?;
        }
        Ok(())
    }
}

impl<T: Transport> Transport for TlsStream<T> {
    async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.session.read_plaintext(buf).map_err(io::Error::other)? {
                ReadOutcome::Data(read) => return Ok(read),
                ReadOutcome::Closed => return Ok(0),
                ReadOutcome::WouldBlock => {}
            }
            if self.session.has_output() {
                self.flush_tls().await?;
            }
            let read = self.inner.read(&mut self.scratch).await?;
            if read == 0 {
                self.session.feed_eof().map_err(io::Error::other)?;
                return match self.session.read_plaintext(buf).map_err(io::Error::other)? {
                    ReadOutcome::Data(read) => Ok(read),
                    ReadOutcome::Closed | ReadOutcome::WouldBlock => Ok(0),
                };
            }
            self.session
                .feed(&self.scratch[..read])
                .map_err(io::Error::other)?;
            self.flush_tls().await?;
        }
    }

    async fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.session
            .write_plaintext(data)
            .map_err(io::Error::other)?;
        self.flush_tls().await
    }

    async fn shutdown(&mut self) -> io::Result<()> {
        self.session.close().map_err(io::Error::other)?;
        self.flush_tls().await?;
        self.inner.shutdown().await
    }
}
