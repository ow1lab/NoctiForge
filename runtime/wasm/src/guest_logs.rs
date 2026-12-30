//! Host-attributed, bounded WASI output. Guest bytes never become tracing fields.
use std::{
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    task::{Context, Poll},
};

use async_trait::async_trait;
use bytes::Bytes;
use runtime_core::ExecutionLimits;
use tokio::io::AsyncWrite;
use tracing::Span;
use wasmtime_wasi::{
    cli::{IsTerminal, StdoutStream},
    p2::{OutputStream, Pollable, StreamResult},
};

#[derive(Clone)]
pub struct GuestLogs(Arc<Mutex<State>>);

struct State {
    invocation_id: Option<String>,
    span: Span,
    remaining: usize,
    record_bytes: usize,
    truncated: bool,
    startup: bool,
    stdout: Line,
    stderr: Line,
}

#[derive(Default)]
struct Line {
    bytes: Vec<u8>,
    dropping: bool,
}

impl GuestLogs {
    pub(super) fn new(limits: &ExecutionLimits) -> Self {
        Self(Arc::new(Mutex::new(State {
            invocation_id: noctiforge_observability::current_id(),
            span: Span::current(),
            remaining: limits.guest_log_bytes,
            record_bytes: limits.guest_log_record_bytes,
            truncated: false,
            startup: true,
            stdout: Line::default(),
            stderr: Line::default(),
        })))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Output must never fail guest execution, even after a poisoned host lock.
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn stream(&self, stderr: bool) -> GuestStream {
        GuestStream {
            logs: self.clone(),
            stderr,
        }
    }

    pub(super) fn invocation(&self, limits: &ExecutionLimits) -> FlushOnDrop {
        let mut state = self.state();
        let id = noctiforge_observability::current_id();
        // Only the triggering invocation may spend the startup budget's remainder.
        // A missing host ID cannot establish that these are the same invocation.
        if !state.startup || id.is_none() || state.invocation_id != id {
            state.remaining = limits.guest_log_bytes;
            state.truncated = false;
        }
        state.startup = false;
        state.invocation_id = id;
        state.span = Span::current();
        state.stdout = Line::default();
        state.stderr = Line::default();
        drop(state);
        FlushOnDrop(self.clone())
    }

    pub(super) fn flush_guard(&self) -> FlushOnDrop {
        FlushOnDrop(self.clone())
    }

    fn write(&self, stderr: bool, bytes: &[u8]) {
        let mut state = self.state();
        let accepted = bytes.len().min(state.remaining);
        state.remaining = state.remaining.saturating_sub(accepted);
        for &byte in bytes.iter().take(accepted) {
            if byte == b'\n' {
                if !state.line(stderr).dropping {
                    state.emit(stderr, true);
                }
                state.line(stderr).dropping = false;
            } else if !state.line(stderr).dropping {
                if state.line(stderr).bytes.len() == state.record_bytes {
                    state.emit(stderr, false);
                    state.line(stderr).dropping = true;
                    state.truncate(stderr);
                } else {
                    state.line(stderr).bytes.push(byte);
                }
            }
        }
        if accepted < bytes.len() {
            // Flush prefixes before the marker, including the other stream.
            state.flush();
            state.truncate(stderr);
        }
    }
}

impl State {
    const fn line(&mut self, stderr: bool) -> &mut Line {
        if stderr {
            &mut self.stderr
        } else {
            &mut self.stdout
        }
    }

    fn event(&self, stderr: bool, message: &str, truncated: bool) {
        let stream = if stderr { "stderr" } else { "stdout" };
        let _entered = self.span.enter();
        // Component comes from the host logger (worker or cli), not this library.
        tracing::info!(
            log_kind = "guest",
            invocation_id = self.invocation_id.as_deref(),
            stream,
            truncated,
            message = message,
        );
    }

    fn emit(&mut self, stderr: bool, empty: bool) {
        let bytes = std::mem::take(&mut self.line(stderr).bytes);
        if !empty && bytes.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(&bytes);
        // Lossy UTF-8 conversion can expand invalid bytes; cap the actual record.
        let record_bytes = self
            .record_bytes
            .min(bytes.len().saturating_add(self.remaining));
        let end = text
            .char_indices()
            .map(|(offset, character)| offset.saturating_add(character.len_utf8()))
            .take_while(|end| *end <= record_bytes)
            .last()
            .unwrap_or(0);
        let message = text.get(..end).unwrap_or_default();
        self.remaining = self
            .remaining
            .saturating_sub(message.len().saturating_sub(bytes.len()));
        self.event(stderr, message, false);
        if end < text.len() {
            self.truncate(stderr);
        }
    }

    fn truncate(&mut self, stderr: bool) {
        if !self.truncated {
            self.truncated = true;
            // A single host-authored control record is outside the guest budget.
            self.event(stderr, "Guest output truncated", true);
        }
    }

    fn flush(&mut self) {
        self.emit(false, false);
        self.emit(true, false);
    }
}

pub struct FlushOnDrop(GuestLogs);
impl Drop for FlushOnDrop {
    fn drop(&mut self) {
        self.0.state().flush();
    }
}

#[derive(Clone)]
pub struct GuestStream {
    logs: GuestLogs,
    stderr: bool,
}

impl IsTerminal for GuestStream {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdoutStream for GuestStream {
    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        Box::new(self.clone())
    }

    fn p2_stream(&self) -> Box<dyn OutputStream> {
        // Avoid adapter background tasks: writes and attribution finish together.
        Box::new(self.clone())
    }
}

#[async_trait]
impl Pollable for GuestStream {
    async fn ready(&mut self) {}
}

impl OutputStream for GuestStream {
    fn write(&mut self, bytes: Bytes) -> StreamResult<()> {
        self.logs.write(self.stderr, &bytes);
        Ok(())
    }

    fn flush(&mut self) -> StreamResult<()> {
        // WASI fd_write flushes every write; preserve partial lines until the
        // invocation guard is dropped rather than splitting on write boundaries.
        Ok(())
    }

    fn check_write(&mut self) -> StreamResult<usize> {
        // Always accept and discard excess rather than failing guest I/O.
        Ok(8192)
    }
}

impl AsyncWrite for GuestStream {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        self.logs.write(self.stderr, bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
