use super::Stats;
use crate::mqtt::broker::MeshcoreHandler;
use std::{io, net::SocketAddr, time::Duration};
use tokio::{
    io::AsyncReadExt,
    net::{
        TcpStream,
        tcp::{ReadHalf, WriteHalf},
    },
};

pub(crate) struct Output {
    handler: MeshcoreHandler,
    source: SocketAddr,
    stats: Stats,
    counted: bool,
    subscriber: bool,
}
impl Output {
    pub(crate) fn new(handler: MeshcoreHandler, source: SocketAddr) -> Self {
        Self {
            stats: handler.ingress().stats(),
            handler,
            source,
            counted: false,
            subscriber: false,
        }
    }
    fn observe(&mut self, reader: &TcpStream, writer: &TcpStream, next: usize) {
        if self.counted {
            return;
        }
        let Some(pending) = pending(reader, writer).and_then(|n| n.checked_add(next)) else {
            self.stats.update(|e| e.socket_error = true);
            return;
        };
        if pending <= 1 << 20 {
            return;
        }
        if !self.subscriber {
            self.subscriber = self.handler.subscriber_transport(self.source);
        }
        if over_budget(pending, self.subscriber) {
            self.counted = true;
            self.stats.update(|e| e.slow += 1);
        }
    }

    /// Keep a single bounded copy buffer. Sample the live queues before the
    /// next write and periodically while waiting for a stalled peer.
    pub(crate) async fn copy(
        mut self,
        reader: &mut ReadHalf<'_>,
        writer: &mut WriteHalf<'_>,
    ) -> io::Result<()> {
        let mut buf = vec![0; 8192];
        let _bytes = self.stats.reserve(buf.len());
        loop {
            let n = reader.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            let mut chunk = &buf[..n];
            while !chunk.is_empty() {
                self.observe(reader.as_ref(), writer.as_ref(), chunk.len());
                match writer.as_ref().try_write(chunk) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(sent) => chunk = &chunk[sent..],
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        if let Ok(ready) = tokio::time::timeout(
                            Duration::from_millis(100),
                            writer.as_ref().writable(),
                        )
                        .await
                        {
                            ready?;
                        }
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }
}

fn over_budget(bytes: usize, subscriber: bool) -> bool {
    bytes > if subscriber { 32 << 20 } else { 1 << 20 }
}
#[cfg(target_os = "linux")]
fn pending(reader: &TcpStream, writer: &TcpStream) -> Option<usize> {
    use std::os::fd::AsRawFd;
    fn queue(stream: &TcpStream, request: libc::Ioctl) -> Option<usize> {
        let mut count: libc::c_int = 0;
        // SAFETY: this live borrowed TCP fd outlives ioctl. Both callers use
        // read-only queue queries writing a single aligned int to count.
        if unsafe { libc::ioctl(stream.as_raw_fd(), request, &mut count) } == 0 {
            usize::try_from(count).ok()
        } else {
            None
        }
    }
    queue(reader, libc::FIONREAD)?.checked_add(queue(writer, libc::TIOCOUTQ)?)
}
#[cfg(not(target_os = "linux"))]
fn pending(_: &TcpStream, _: &TcpStream) -> Option<usize> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn budgets_are_strict() {
        for (sub, max) in [(false, 1 << 20), (true, 32 << 20)] {
            assert!(!over_budget(max, sub));
            assert!(over_budget(max + 1, sub));
        }
    }
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn pending_includes_unread_loopback_data() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut sender = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (reader, _) = listener.accept().await.unwrap();
        sender.write_all(&[1; 1024]).await.unwrap();
        reader.readable().await.unwrap();
        assert!(pending(&reader, &reader).unwrap() >= 1024);
    }
}
