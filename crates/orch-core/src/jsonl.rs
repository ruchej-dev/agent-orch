//! Strict JSONL framing for the pi RPC wire.
//!
//! Records are split only on LF (`\n`), an optional preceding CR is stripped, and Unicode line or
//! paragraph separators inside strings are left alone. A line over the size cap is refused instead
//! of growing a `String` without bound.

use std::fmt;
use std::io::Read;

/// The largest single record `JsonlReader::new` accepts by default, in bytes.
pub const DEFAULT_MAX_RECORD_BYTES: usize = 4 * 1024 * 1024;

/// The byte stream could not produce another record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineError {
    /// The underlying reader failed.
    Io(String),
    /// The record exceeded the reader's cap before its terminating LF; the rest of the record was
    /// discarded so the next call can read the following record.
    TooLong { limit: usize },
    /// The record was not valid UTF-8.
    InvalidUtf8,
}

impl fmt::Display for LineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(f, "cannot read the stream: {message}"),
            Self::TooLong { limit } => write!(f, "a record is larger than {limit} bytes"),
            Self::InvalidUtf8 => f.write_str("a record is not valid UTF-8"),
        }
    }
}

impl std::error::Error for LineError {}

/// Splits a byte stream into LF-terminated JSONL records.
pub struct JsonlReader<R: Read> {
    inner: R,
    pending: Vec<u8>,
    eof: bool,
    max_record_bytes: usize,
    discarding: bool,
    scan_from: usize,
}

impl<R: Read> JsonlReader<R> {
    /// Wraps `inner` with the default [`DEFAULT_MAX_RECORD_BYTES`] cap; no bytes are read until
    /// [`JsonlReader::next_record`] is called.
    pub fn new(inner: R) -> Self {
        Self::with_max_record_bytes(inner, DEFAULT_MAX_RECORD_BYTES)
    }

    /// Wraps `inner` with a custom record cap, for wires that carry large tool results.
    pub fn with_max_record_bytes(inner: R, max_record_bytes: usize) -> Self {
        Self {
            inner,
            pending: Vec::new(),
            eof: false,
            max_record_bytes: max_record_bytes.max(1),
            discarding: false,
            scan_from: 0,
        }
    }

    /// The largest record, in bytes, this reader accepts before its terminating LF.
    pub fn max_record_bytes(&self) -> usize {
        self.max_record_bytes
    }

    /// Reads one record without its terminating LF and optional CR; `None` means clean EOF.
    ///
    /// An oversized record is consumed through its LF and reported once as [`LineError::TooLong`];
    /// memory stays bounded and the next call resumes with the following record.
    pub fn next_record(&mut self) -> Result<Option<String>, LineError> {
        loop {
            if self.discarding {
                if let Some(index) = self.pending.iter().position(|byte| *byte == b'\n') {
                    self.pending.drain(..=index);
                    self.discarding = false;
                    return Err(LineError::TooLong { limit: self.max_record_bytes });
                }
                self.pending.clear();
                if self.eof {
                    self.discarding = false;
                    return Err(LineError::TooLong { limit: self.max_record_bytes });
                }
                self.read_chunk()?;
                continue;
            }
            let newline = self
                .pending
                .get(self.scan_from..)
                .and_then(|tail| tail.iter().position(|byte| *byte == b'\n'))
                .map(|offset| self.scan_from.saturating_add(offset));
            if let Some(index) = newline {
                let mut line: Vec<u8> = self.pending.drain(..=index).collect();
                self.scan_from = 0;
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.len() > self.max_record_bytes {
                    return Err(LineError::TooLong { limit: self.max_record_bytes });
                }
                return String::from_utf8(line).map(Some).map_err(|_| LineError::InvalidUtf8);
            }
            if self.pending.len() > self.max_record_bytes {
                self.pending.clear();
                self.scan_from = 0;
                self.discarding = true;
                continue;
            }
            if self.eof {
                if self.pending.is_empty() {
                    return Ok(None);
                }
                let mut line = std::mem::take(&mut self.pending);
                self.scan_from = 0;
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.len() > self.max_record_bytes {
                    return Err(LineError::TooLong { limit: self.max_record_bytes });
                }
                return String::from_utf8(line).map(Some).map_err(|_| LineError::InvalidUtf8);
            }
            self.scan_from = self.pending.len();
            self.read_chunk()?;
        }
    }

    fn read_chunk(&mut self) -> Result<(), LineError> {
        let mut chunk = [0u8; 8192];
        match self.inner.read(&mut chunk) {
            Ok(0) => self.eof = true,
            Ok(count) => {
                if let Some(bytes) = chunk.get(..count) {
                    self.pending.extend_from_slice(bytes);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(LineError::Io(error.to_string())),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct OneByte<R: Read>(R);

    impl<R: Read> Read for OneByte<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let Some(slot) = buf.first_mut() else {
                return Ok(0);
            };
            let mut byte = [0u8; 1];
            let count = self.0.read(&mut byte)?;
            if count == 1 {
                *slot = byte[0];
            }
            Ok(count)
        }
    }

    #[test]
    fn splits_on_lf_only_and_strips_cr() -> Result<(), LineError> {
        let input = "{\"text\":\"a\u{2028}b\"}\r\n{\"ok\":true}\n";
        let mut reader = JsonlReader::new(OneByte(Cursor::new(input.as_bytes())));
        assert_eq!(reader.next_record()?.as_deref(), Some("{\"text\":\"a\u{2028}b\"}"));
        assert_eq!(reader.next_record()?.as_deref(), Some("{\"ok\":true}"));
        assert_eq!(reader.next_record()?, None);
        Ok(())
    }

    #[test]
    fn returns_a_final_record_without_a_newline() -> Result<(), LineError> {
        let mut reader = JsonlReader::new(Cursor::new(b"one\ntwo".as_slice()));
        assert_eq!(reader.next_record()?.as_deref(), Some("one"));
        assert_eq!(reader.next_record()?.as_deref(), Some("two"));
        assert_eq!(reader.next_record()?, None);
        Ok(())
    }

    #[test]
    fn refuses_invalid_utf8_instead_of_panicking() {
        let mut reader = JsonlReader::new(Cursor::new([0xff, b'\n']));
        assert_eq!(reader.next_record(), Err(LineError::InvalidUtf8));
    }

    #[test]
    fn accepts_a_custom_cap_and_resumes_after_an_oversized_record() -> Result<(), LineError> {
        let input = "12345\nabcdefgh\nok\n";
        let mut reader = JsonlReader::with_max_record_bytes(Cursor::new(input.as_bytes()), 4);
        assert_eq!(reader.max_record_bytes(), 4);
        assert_eq!(reader.next_record(), Err(LineError::TooLong { limit: 4 }));
        assert_eq!(reader.next_record(), Err(LineError::TooLong { limit: 4 }));
        assert_eq!(reader.next_record()?.as_deref(), Some("ok"));
        assert_eq!(reader.next_record()?, None);
        Ok(())
    }

    #[test]
    fn a_bounded_reader_keeps_the_next_record_after_a_long_unterminated_chunk() -> Result<(), LineError> {
        let mut bytes = vec![b'x'; 100_000];
        bytes.extend_from_slice(b"\nafter\n");
        let mut reader = JsonlReader::with_max_record_bytes(OneByte(Cursor::new(bytes)), 1024);
        assert_eq!(reader.next_record(), Err(LineError::TooLong { limit: 1024 }));
        assert_eq!(reader.next_record()?.as_deref(), Some("after"));
        assert_eq!(reader.next_record()?, None);
        Ok(())
    }
}
