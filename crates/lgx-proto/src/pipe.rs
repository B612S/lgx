//! In-memory reliable byte streams for transport-layer tests.
//!
//! Production uses a QUIC bidirectional stream (`lgx_quic::QuicStream`). The
//! secure-handshake and record-layer tests only need a blocking byte pipe, so
//! they use this module through the `test-transport` feature instead of
//! using a real network socket.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

struct Incoming {
    buf: Mutex<VecDeque<u8>>,
    cv: Condvar,
}

/// One endpoint of an in-memory bidirectional byte pipe.
pub struct PipeStream {
    rx: Arc<Incoming>,
    tx: Arc<Incoming>,
    closed: Arc<AtomicBool>,
    refs: Arc<AtomicUsize>,
    read_timeout: Arc<Mutex<Option<Duration>>>,
    write_timeout: Arc<Mutex<Option<Duration>>>,
}

impl PipeStream {
    fn new(
        rx: Arc<Incoming>,
        tx: Arc<Incoming>,
        closed: Arc<AtomicBool>,
        refs: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            rx,
            tx,
            closed,
            refs,
            read_timeout: Arc::new(Mutex::new(None)),
            write_timeout: Arc::new(Mutex::new(None)),
        }
    }

    fn notify_both(&self) {
        self.rx.cv.notify_all();
        self.tx.cv.notify_all();
    }
}

impl Clone for PipeStream {
    fn clone(&self) -> Self {
        self.refs.fetch_add(1, Ordering::SeqCst);
        Self {
            rx: Arc::clone(&self.rx),
            tx: Arc::clone(&self.tx),
            closed: Arc::clone(&self.closed),
            refs: Arc::clone(&self.refs),
            read_timeout: Arc::clone(&self.read_timeout),
            write_timeout: Arc::clone(&self.write_timeout),
        }
    }
}

impl Drop for PipeStream {
    fn drop(&mut self) {
        if self.refs.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.closed.store(true, Ordering::SeqCst);
            self.notify_both();
        }
    }
}

/// A client/server pair of connected in-memory streams.
pub fn pipe_pair() -> (PipeStream, PipeStream) {
    let a = Arc::new(Incoming {
        buf: Mutex::new(VecDeque::new()),
        cv: Condvar::new(),
    });
    let b = Arc::new(Incoming {
        buf: Mutex::new(VecDeque::new()),
        cv: Condvar::new(),
    });
    let closed = Arc::new(AtomicBool::new(false));
    let a_stream = PipeStream::new(
        Arc::clone(&a),
        Arc::clone(&b),
        Arc::clone(&closed),
        Arc::new(AtomicUsize::new(1)),
    );
    let b_stream = PipeStream::new(
        b,
        a,
        closed,
        Arc::new(AtomicUsize::new(1)),
    );
    (a_stream, b_stream)
}

impl Read for PipeStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut buf = self.rx.buf.lock().map_err(|_| io::Error::other("pipe lock"))?;
        loop {
            if !buf.is_empty() {
                let n = out.len().min(buf.len());
                for slot in out.iter_mut().take(n) {
                    *slot = buf.pop_front().expect("buffered byte");
                }
                return Ok(n);
            }
            if self.closed.load(Ordering::SeqCst) {
                return Ok(0);
            }
            let timeout = *self
                .read_timeout
                .lock()
                .map_err(|_| io::Error::other("pipe timeout lock"))?;
            if let Some(timeout) = timeout {
                let (guard, result) = self
                    .rx
                    .cv
                    .wait_timeout(buf, timeout)
                    .map_err(|_| io::Error::other("pipe wait"))?;
                buf = guard;
                if result.timed_out() && buf.is_empty() && !self.closed.load(Ordering::SeqCst) {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "pipe read timeout"));
                }
            } else {
                buf = self
                    .rx
                    .cv
                    .wait(buf)
                    .map_err(|_| io::Error::other("pipe wait"))?;
            }
        }
    }
}

impl Write for PipeStream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"));
        }
        let mut buf = self.tx.buf.lock().map_err(|_| io::Error::other("pipe lock"))?;
        buf.extend(data);
        self.tx.cv.notify_all();
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl crate::secure::Stream for PipeStream {
    fn try_clone_stream(&self) -> io::Result<Box<dyn crate::secure::Stream>> {
        Ok(Box::new(self.clone()))
    }

    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        *self
            .read_timeout
            .lock()
            .map_err(|_| io::Error::other("pipe timeout lock"))? = timeout;
        Ok(())
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        *self
            .write_timeout
            .lock()
            .map_err(|_| io::Error::other("pipe timeout lock"))? = timeout;
        Ok(())
    }

    fn shutdown_stream(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.notify_both();
    }
}
