// Copyright (C) 2026-2027 Daniel Mueller <deso@posteo.net>
// SPDX-License-Identifier: GPL-3.0-or-later

//! A module for splitting a byte stream into its lines.

use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result;

/// The number of bytes we read from the source at a time.
const CAPACITY: usize = 16 * 1024;
/// The longest single line we are willing to assemble.
const MAX_LINE: usize = 1024 * 1024;


/// A type splitting a stream of bytes into its lines.
///
/// Input is read in chunks of a bounded size and lines are handed out
/// as slices into the buffer these chunks accumulate in, so that a
/// stream of any size is processed without keeping it around.
#[derive(Debug)]
pub(crate) struct Lines<R> {
  /// The source the bytes are read from.
  reader: R,
  /// The buffer chunks are read into.
  buf: Vec<u8>,
  /// The number of bytes at the front of `buf` that hold input.
  filled: usize,
  /// The number of bytes at the front of `buf` that were handed out.
  used: usize,
  /// Whether the source is exhausted.
  eof: bool,
}

impl<R: Read> Lines<R> {
  /// Create a `Lines` object reading from `reader` with the default
  /// chunk size.
  #[inline]
  pub fn new(reader: R) -> Self {
    Self::with_capacity(reader, CAPACITY)
  }

  /// Create a `Lines` object reading from `reader` in chunks of at
  /// most `capacity` bytes.
  fn with_capacity(reader: R, capacity: usize) -> Self {
    Self {
      reader,
      buf: vec![0; capacity],
      filled: 0,
      used: 0,
      eof: false,
    }
  }

  /// Retrieve the next line of input, without its trailing line feed.
  ///
  /// The line is a slice into the buffer we read into, which is why
  /// this is a method and not an `Iterator`: an item cannot borrow
  /// from the very object it is handed out by. A line is therefore only
  /// valid until the next call.
  ///
  /// # Errors
  ///
  /// Fails if a single line is longer than [`MAX_LINE`] bytes, as well
  /// as on any error the source reports.
  pub fn next_line(&mut self) -> Result<Option<&[u8]>> {
    let mut scanned = self.used;
    loop {
      let newline = self.buf[scanned..self.filled]
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|index| scanned + index);
      let line_len = newline.unwrap_or(self.filled) - self.used;
      if line_len > MAX_LINE {
        return Err(Error::new(
          ErrorKind::InvalidData,
          format!("encountered line longer than {MAX_LINE} bytes"),
        ))
      }

      if let Some(end) = newline {
        let line = &self.buf[self.used..end];
        self.used = end + 1;
        return Ok(Some(line))
      }

      scanned = self.filled;
      if self.eof {
        if self.used == self.filled {
          return Ok(None)
        }
        // Whatever is left over is a line of its own, just without a
        // trailing line feed.
        let line = &self.buf[self.used..self.filled];
        self.used = self.filled;
        return Ok(Some(line))
      }

      // `fill` may compact the buffer, so save the offset needed to adjust
      // the local search cursor afterwards.
      let consumed = self.used;
      if !self.fill()? {
        self.eof = true;
      }
      scanned -= consumed;
    }
  }

  /// Move what was not handed out of the buffer to its front and read
  /// the next chunk into the space behind it, returning whether bytes
  /// were read.
  fn fill(&mut self) -> Result<bool> {
    if self.used != 0 {
      // We never split a line across two buffers, so what is left of
      // the previous chunk has to make way for the rest of the line it
      // belongs to.
      let () = self.buf.copy_within(self.used..self.filled, 0);
      self.filled -= self.used;
      self.used = 0;
    }

    if self.filled == self.buf.len() {
      // Keep one extra byte so a line at the limit can be distinguished
      // from a longer line by its terminator or by EOF.
      let size = (2 * self.buf.len()).min(MAX_LINE + 1);
      let () = self.buf.resize(size, 0);
    }

    let count = self.reader.read(&mut self.buf[self.filled..])?;
    self.filled += count;
    Ok(count != 0)
  }
}


#[cfg(test)]
mod tests {
  use super::*;


  /// Retrieve all lines of `input`, reading `capacity` bytes at a
  /// time.
  fn collect(input: &[u8], capacity: usize) -> Vec<String> {
    let mut lines = Lines::with_capacity(input, capacity);
    let mut result = Vec::new();

    while let Some(line) = lines.next_line().unwrap() {
      result.push(str::from_utf8(line).unwrap().to_owned());
    }
    result
  }

  /// Verify that lines straddling a chunk boundary are assembled
  /// correctly, no matter how small the chunks are.
  #[test]
  fn lines_straddling_chunks() {
    let input = b"one\ntwothree\n\nfour\n";

    for capacity in 1..input.len() + 4 {
      assert_eq!(
        collect(input, capacity),
        ["one", "twothree", "", "four"],
        "capacity: {capacity}"
      );
    }
  }

  /// Check that a line longer than the buffer is assembled by growing
  /// it, without the chunks before it getting lost.
  #[test]
  fn long_line_assembly() {
    let mut input = b"first\n".to_vec();
    input.extend(vec![b'a'; 4096]);
    input.extend(b"\nlast\n");

    let lines = collect(&input, 8);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "first");
    assert_eq!(lines[1], "a".repeat(4096));
    assert_eq!(lines[2], "last");
  }

  /// Ensure that a line not terminated by a line feed is still
  /// reported, and reported only once.
  #[test]
  fn unterminated_final_line() {
    assert_eq!(collect(b"one\ntwo", 4), ["one", "two"]);
    assert_eq!(collect(b"one\ntwo\n", 4), ["one", "two"]);
  }

  /// Check that input without any content yields no lines at all.
  #[test]
  fn empty_input_yields_no_lines() {
    assert!(collect(b"", 8).is_empty());
    assert_eq!(collect(b"\n", 8), [""]);
  }

  /// Test that a line at the length limit is accepted with or without a
  /// trailing line feed.
  #[test]
  fn maximum_length_line_is_accepted() {
    for suffix in [b"\n".as_slice(), b"".as_slice()] {
      let mut input = vec![b'a'; MAX_LINE];
      let () = input.extend_from_slice(suffix);

      let lines = collect(&input, 1024);
      assert_eq!(lines.len(), 1);
      assert_eq!(lines[0].len(), MAX_LINE);
      assert!(lines[0].bytes().all(|byte| byte == b'a'));
    }
  }

  /// Verify that a line exceeding our patience is reported as an
  /// error rather than assembled or dropped silently.
  #[test]
  fn over_long_line_is_rejected() {
    let mut input = vec![b'a'; MAX_LINE + 1];
    let () = input.extend(b"\nnext\n");

    let mut lines = Lines::with_capacity(input.as_slice(), 1024);
    let error = lines.next_line().err().unwrap();
    assert!(error.to_string().contains("line longer than"));
  }
}
