//! Strict JSONL framing for the pi RPC wire.
//!
//! Records are split only on LF (`\n`), an optional preceding CR is stripped, and Unicode line or
//! paragraph separators inside strings are left alone. A line over the size cap is refused instead
//! of growing a `String` without bound.

use std::fmt;
use std::io::Read;

/// The largest single protocol record the reader accepts, in bytes.
const MAX_RECORD_BYTES: usize = 4 * 1024 * 1024;

/// The byte stream could not produce another record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineError {
    /// The underlying reader failed.
    Io(String),
    /// The record exceeded [`MAX_RECORD_BYTES`] before its terminating LF.
    TooLong,
    /// The record was not valid UTF-8.
    InvalidUtf8,
}

impl fmt::Display for LineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(f, "cannot read the stream: {message}"),
            Self::TooLong => write!(f, "a record is larger than {MAX_RECORD_BYTES} bytes"),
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
}

impl<R: Read> JsonlReader<R> {
    /// Wraps `inner`; no bytes are read until [`JsonlReader::next_record`] is called.
    pub fn new(inner: R) -> Self {
        Self { inner, pending: Vec::new(), eof: false }
    }

    /// Reads one record without its terminating LF and optional CR; `None` means clean EOF.
    pub fn next_record(&mut self) -> Result<Option<String>, LineError> {
        loop {
            if let Some(index) = self.pending.iter().position(|byte| *byte == b'\n') {
                let mut line: Vec<u8> = self.pending.drain(..=index).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.len() > MAX_RECORD_BYTES {
                    return Err(LineError::TooLong);
                }
                return String::from_utf8(line).map(Some).map_err(|_| LineError::InvalidUtf8);
            }
            if self.pending.len() > MAX_RECORD_BYTES {
                return Err(LineError::TooLong);
            }
            if self.eof {
                if self.pending.is_empty() {
                    return Ok(None);
                }
                let mut line = std::mem::take(&mut self.pending);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return String::from_utf8(line).map(Some).map_err(|_| LineError::InvalidUtf8);
            }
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
        }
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
}
