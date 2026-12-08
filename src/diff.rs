// Copyright (C) 2022-2026 Daniel Mueller <deso@posteo.net>
// SPDX-License-Identifier: GPL-3.0-or-later

//! A module for parsing diffs.

use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result as IoResult;
use std::str::FromStr;
use std::str::Utf8Error;

use crate::lines::Lines;


/// Split `text` at its first occurrence of `separator`, dropping the
/// separator itself.
fn split_once(text: &[u8], separator: u8) -> Option<(&[u8], &[u8])> {
  let index = text.iter().position(|byte| *byte == separator)?;
  Some((&text[..index], &text[index + 1..]))
}


/// Check whether a line starts with a character that indicates a line
/// outside of the actual diff.
fn is_no_diff_line(line: &[u8]) -> bool {
  line
    .first()
    .is_some_and(|byte| !matches!(byte, b'+' | b'-' | b' '))
}


/// Check whether a line belongs to a hunk, as opposed to describing
/// the diff around it.
fn is_diff_line(line: &[u8]) -> bool {
  // Aside from '+' and '-' we have a "continuation" character ('\') in
  // here which essentially just indicates a line that is being ignored.
  // This character is used (in conjunction with the string "No newline
  // at end of file") to indicate that a newline symbol at the end of a
  // file is added or removed, for instance.
  matches!(line.first(), Some(b'+' | b'-' | b' ' | b'\\'))
}


/// Extract the file name from a header line that starts with `prefix`.
fn parse_file_name<'l>(line: &'l [u8], prefix: &[u8]) -> Option<&'l [u8]> {
  let rest = line.strip_prefix(prefix)?;
  // The name is delimited by white space on both sides: it may be
  // preceded by more of the marker and be followed by a timestamp.
  let start = rest
    .iter()
    .position(|byte| !matches!(byte, b' ' | b'\t'))
    .unwrap_or(rest.len());
  let end = rest[start..]
    .iter()
    .position(|byte| matches!(byte, b' ' | b'\t'))
    .unwrap_or(rest.len() - start);

  let file = &rest[start..start + end];
  (!file.is_empty()).then_some(file)
}


/// Check whether the text consists of one or more ASCII digits.
fn is_numeric(text: &[u8]) -> bool {
  !text.is_empty() && text.iter().all(u8::is_ascii_digit)
}


/// Spell the number a sequence of ASCII digits stands for, reporting
/// `None` for anything that is not a number or does not fit.
fn parse_number(digits: &[u8]) -> Option<usize> {
  if digits.is_empty() {
    return None
  }

  digits.iter().try_fold(0usize, |number, digit| {
    let digit = digit.checked_sub(b'0')?;
    number.checked_mul(10)?.checked_add(usize::from(digit))
  })
}


/// One side of a hunk header: the operation it announces, the line it
/// starts at, and the number of lines it covers, which a single line
/// may leave out.
type HunkRange<'a> = (Op, &'a [u8], Option<&'a [u8]>);


/// Split a hunk range such as "-123,45" into its operation, start
/// line, and optional line count.
fn parse_range(range: &[u8]) -> Option<HunkRange<'_>> {
  let (op, rest) = match *range.first()? {
    b'+' => (Op::Add, &range[1..]),
    b'-' => (Op::Sub, &range[1..]),
    _ => return None,
  };
  let (start, count) = match split_once(rest, b',') {
    Some((start, count)) => (start, Some(count)),
    None => (rest, None),
  };
  let valid = is_numeric(start) && count.is_none_or(is_numeric);
  valid.then_some((op, start, count))
}


/// Split a hunk header such as "@@ -1,2 +3,4 @@" into the ranges of
/// the source and the destination file.
fn parse_hunk_header(line: &[u8]) -> Option<(&[u8], &[u8])> {
  let rest = line.strip_prefix(b"@@ ")?;
  let (src_range, rest) = split_once(rest, b' ')?;
  let (dst_range, rest) = split_once(rest, b' ')?;

  let terminated = rest.starts_with(b"@@");
  terminated.then_some((src_range, dst_range))
}


/// An enumeration of the supported operations in a diff.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
  /// Lines are being added.
  Add,
  /// Lines are being removed.
  Sub,
}

impl FromStr for Op {
  type Err = ();

  fn from_str(s: &str) -> Result<Self, Self::Err> {
    match s {
      "+" => Ok(Self::Add),
      "-" => Ok(Self::Sub),
      _ => Err(()),
    }
  }
}


/// An object capturing meta data about a diff.
#[derive(Clone, Copy, Debug)]
pub struct File<'f> {
  /// The file the diff belongs to.
  pub file: &'f str,
  /// Whether the diff adds or removes lines.
  pub op: Op,
  /// The start line of the diff.
  pub line: usize,
  /// The number of lines in the diff.
  pub count: usize,
}


/// Assemble a [`File`] out of a hunk range and the name of the file the
/// range is about.
fn assemble_file<'f>(range: HunkRange<'_>, file: &'f str, line: &[u8]) -> IoResult<File<'f>> {
  let (op, start, count) = range;

  let line_number = parse_number(start).ok_or_else(|| {
    let line = String::from_utf8_lossy(line);
    invalid_data(format!(
      r#"failed to parse start line number in line: "{line}"#
    ))
  })?;
  // Because a diff header might not contain counts if only a single
  // line is affected, we provide the default "1" here.
  let count = parse_number(count.unwrap_or(b"1")).ok_or_else(|| {
    let line = String::from_utf8_lossy(line);
    invalid_data(format!(r#"failed to parse line count in line: "{line}"#))
  })?;

  let file = File {
    file,
    op,
    line: line_number,
    count,
  };
  Ok(file)
}

/// Compose the error reported for a line that does not fit the state we
/// are in.
fn unexpected_line(line: &[u8], state: State) -> Error {
  let line = String::from_utf8_lossy(line);
  invalid_data(format!(
    r#"encountered unexpected line: "{line}" (state: {state:?})"#
  ))
}


/// Compose the error reported for a file name that is not valid UTF-8,
/// the one place our interface insists on text.
fn invalid_name(name: &[u8], error: Utf8Error) -> Error {
  let name = String::from_utf8_lossy(name);
  invalid_data(format!(
    r#"encountered invalid UTF-8 in file name: "{name}": {error}"#
  ))
}


/// An enumeration of all the states our parser can be in.
#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
  /// The state when we expect a new file to start.
  Start,
  /// The state after we parsed the source file header part.
  Src,
  /// The state after we parsed the destination file header part.
  Dst,
  /// The state after we parsed the entire header.
  Hdr,
}


/// Compose the error we report for input that is not the diff we
/// expected.
fn invalid_data(msg: String) -> Error {
  Error::new(ErrorKind::InvalidData, msg)
}


/// A type interpreting a diff and extracting relevant information.
pub struct Parser<R> {
  /// The lines of the diff we are reading.
  lines: Lines<R>,
  state: State,
  /// The name of the source file of the diff we are looking at.
  src: String,
  /// The name of the destination file of the diff we are looking at.
  dst: String,
}

impl<R: Read> Parser<R> {
  /// Create a new `Parser` object that reads its diff from `reader`.
  #[inline]
  pub fn new(reader: R) -> Self {
    Self {
      lines: Lines::new(reader),
      state: State::Start,
      src: String::new(),
      dst: String::new(),
    }
  }

  /// Retrieve the next diff of the input, described by the ranges the
  /// source and the destination file occupy in it.
  ///
  /// The diff is reported as soon as its header line was read, without
  /// waiting for the change it announces or for the rest of the input.
  /// `None` means the input is exhausted.
  ///
  /// # Errors
  ///
  /// The error kind is `InvalidData` for a line that fits neither the
  /// state we are in nor as hunk content, for a hunk header carrying
  /// line numbers too large to be represented, and for any error the
  /// source reports.
  pub fn next_diff(&mut self) -> IoResult<Option<(File<'_>, File<'_>)>> {
    loop {
      let line = match self.lines.next_line()? {
        Some(line) => line,
        None => return Ok(None),
      };

      // We simply ignore any empty lines and do not even hand them into
      // the state for further consideration because they cannot change
      // anything.
      if line.is_empty() {
        continue
      }

      match self.state {
        State::Start => {
          if let Some(name) = parse_file_name(line, b"---") {
            let name = str::from_utf8(name).map_err(|error| invalid_name(name, error))?;
            let () = self.src.clear();
            let () = self.src.push_str(name);
            self.state = State::Src;
          } else if !is_no_diff_line(line) {
            return Err(unexpected_line(line, self.state))
          }
        },
        State::Src => {
          if let Some(name) = parse_file_name(line, b"+++") {
            let name = str::from_utf8(name).map_err(|error| invalid_name(name, error))?;
            let () = self.dst.clear();
            let () = self.dst.push_str(name);
            self.state = State::Dst;
          } else {
            return Err(unexpected_line(line, self.state))
          }
        },
        State::Dst | State::Hdr => {
          let ranges = parse_hunk_header(line).and_then(|(src_range, dst_range)| {
            Some((parse_range(src_range)?, parse_range(dst_range)?))
          });

          if let Some((src_range, dst_range)) = ranges {
            let src = self.src.as_str();
            let dst = self.dst.as_str();
            let src_file = assemble_file(src_range, src, line)?;
            let dst_file = assemble_file(dst_range, dst, line)?;
            self.state = State::Hdr;
            return Ok(Some((src_file, dst_file)))
          }

          if self.state == State::Dst {
            // Nothing but a hunk header fits between a "+++" line and
            // the change it announces.
            return Err(unexpected_line(line, self.state))
          }
          if is_diff_line(line) {
            // Content of the hunk we are in, which holds nothing we are
            // after.
          } else if is_no_diff_line(line) {
            // The file's diff is over. Whatever this line is, it may
            // start the next one.
            self.state = State::Start;
          } else {
            return Err(unexpected_line(line, self.state))
          }
        },
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;


  /// Check that text is split at its first separator, which is dropped
  /// in the process.
  #[test]
  fn text_splitting() {
    assert_eq!(
      split_once(b"-1,2", b','),
      Some((b"-1".as_slice(), b"2".as_slice()))
    );
    assert_eq!(
      split_once(b",2", b','),
      Some((b"".as_slice(), b"2".as_slice()))
    );

    assert_eq!(split_once(b"-12", b','), None);
    assert_eq!(split_once(b"", b','), None);
  }

  /// Verify that we can recognize a line as being outside of an actual
  /// diff correctly.
  #[test]
  fn no_diff_line_detection() {
    assert!(is_no_diff_line(b"@@ -1 +1 @@"));
    assert!(is_no_diff_line(b"\\ No newline at end of file"));
    assert!(is_no_diff_line(b"\t"));
    assert!(is_no_diff_line("\u{a0}".as_bytes()));

    assert!(!is_no_diff_line(b"+added"));
    assert!(!is_no_diff_line(b"-removed"));
    assert!(!is_no_diff_line(b" context"));
    assert!(!is_no_diff_line(b""));
  }

  /// Verify that hunk content is told apart from lines describing it.
  #[test]
  fn diff_line_detection() {
    assert!(is_diff_line(b"+added"));
    assert!(is_diff_line(b"-removed"));
    assert!(is_diff_line(b" context"));
    assert!(is_diff_line(b"\\ No newline at end of file"));

    assert!(!is_diff_line(b"@@ -1,2 +3,4 @@"));
    assert!(!is_diff_line(b"diff --git a/main.c b/main.c"));
    assert!(!is_diff_line(b""));
  }

  /// Check that we can parse a header line containing a file name.
  #[test]
  fn file_name_parsing() {
    assert_eq!(
      parse_file_name(b"--- main.c", b"---"),
      Some(b"main.c".as_slice())
    );
    assert_eq!(
      parse_file_name(b"+++/dev/null", b"+++"),
      Some(b"/dev/null".as_slice())
    );
    assert_eq!(
      parse_file_name(b"+++\tmain.c", b"+++"),
      Some(b"main.c".as_slice())
    );
    assert_eq!(
      parse_file_name(b"--- main.c timestamp", b"---"),
      Some(b"main.c".as_slice())
    );

    assert_eq!(parse_file_name(b"---", b"---"), None);
    assert_eq!(parse_file_name(b"---   ", b"---"), None);
    assert_eq!(parse_file_name(b"+++ main.c", b"---"), None);
  }

  /// Test that we can correctly detect a numeric value.
  #[test]
  fn numeric_text_detection() {
    assert!(is_numeric(b"0"));
    assert!(is_numeric(b"42"));

    assert!(!is_numeric(b""));
    assert!(!is_numeric(b"+42"));
    assert!(!is_numeric(b"4.2"));
    // Non-ASCII digits are not accepted.
    assert!(!is_numeric("\u{0661}".as_bytes()));
  }

  /// Check that a sequence of digits spells the number it stands for.
  #[test]
  fn number_parsing() {
    assert_eq!(parse_number(b"0"), Some(0));
    assert_eq!(parse_number(b"42"), Some(42));
    assert_eq!(parse_number(b"007"), Some(7));

    assert_eq!(parse_number(b""), None);
    assert_eq!(parse_number(b"+42"), None);
    assert_eq!(parse_number(b"4.2"), None);
    // A number we cannot represent is no number at all.
    assert_eq!(parse_number(b"99999999999999999999999"), None);
  }

  /// Make sure that a hunk range can be split up correctly.
  #[test]
  fn hunk_range_parsing() {
    let six = b"6".as_slice();
    let zero = b"0".as_slice();

    assert_eq!(parse_range(b"-6,6"), Some((Op::Sub, six, Some(six))));
    assert_eq!(parse_range(b"+1"), Some((Op::Add, b"1".as_slice(), None)));
    assert_eq!(parse_range(b"-0,0"), Some((Op::Sub, zero, Some(zero))));

    assert_eq!(parse_range(b""), None);
    assert_eq!(parse_range(b"*1,2"), None);
    assert_eq!(parse_range(b"-x,2"), None);
    assert_eq!(parse_range(b"-1,"), None);
    assert_eq!(parse_range(b"-1,2,3"), None);
  }

  /// Make sure a hunk header can be split into the ranges of both
  /// sides of the change.
  #[test]
  fn hunk_header_parsing() {
    assert_eq!(
      parse_hunk_header(b"@@ -1,2 +3,4 @@"),
      Some((b"-1,2".as_slice(), b"+3,4".as_slice()))
    );
    assert_eq!(
      parse_hunk_header(b"@@ -1 +1 @@ int main(void)"),
      Some((b"-1".as_slice(), b"+1".as_slice()))
    );

    assert_eq!(parse_hunk_header(b"@@ -1,2 +3,4"), None);
    assert_eq!(parse_hunk_header(b"@ -1,2 +3,4 @@"), None);
    assert_eq!(parse_hunk_header(b"--- main.c"), None);
  }

  /// Verify that a diff is reported before the rest of the input was
  /// read.
  #[test]
  fn early_diff_reporting() {
    let diff = r#"--- main.c
+++ main.c
@@ -1 +1 @@
-main.c
+main.c
diff --git a/other.c b/other.c
--- a/other.c
Here was a hunk header, once.
"#;

    let mut parser = Parser::new(diff.as_bytes());
    let (src, _dst) = parser.next_diff().unwrap().unwrap();
    assert_eq!(src.file, "main.c");

    let error = parser.next_diff().unwrap_err();
    assert!(error.to_string().contains("unexpected line"));
  }

  /// Test parsing of a very simple one-line-change diff.
  #[test]
  fn parse_simple_diff() {
    let diff = r#"
--- main.c
+++ main.c
@@ -6,6 +6,6 @@ int main(int argc, char const* argv[])
     fprintf(stderr, "Too many arguments.\n");
     return -1;
   }
-  printf("Hello world!");
+  printf("Hello world!\n");
   return 0;
 }"#;

    let mut parser = Parser::new(diff.as_bytes());
    let (src, dst) = parser.next_diff().unwrap().unwrap();
    assert_eq!(src.file, "main.c");
    assert_eq!(src.op, Op::Sub);
    assert_eq!(src.line, 6);
    assert_eq!(src.count, 6);

    assert_eq!(dst.file, "main.c");
    assert_eq!(dst.op, Op::Add);
    assert_eq!(dst.line, 6);
    assert_eq!(dst.count, 6);

    assert!(parser.next_diff().unwrap().is_none());
  }

  /// Check that hunks are reported in the order they appear in, each of
  /// them with the name of the file it belongs to.
  #[test]
  fn hunks_are_reported_in_order() {
    let diff = r#"diff --git a/one.c b/one.c
--- a/one.c
+++ b/one.c
@@ -1 +1 @@
-one
+ONE
@@ -9 +9 @@
-nine
+NINE
diff --git a/two.c b/two.c
--- a/two.c
+++ b/two.c
@@ -1 +1 @@
-two
+TWO
"#;

    let mut parser = Parser::new(diff.as_bytes());
    let mut reported = Vec::new();

    while let Some((src, dst)) = parser.next_diff().unwrap() {
      let name = format!("{} {} {}", src.file, dst.file, src.line);
      reported.push(name);
    }
    assert_eq!(
      reported,
      [
        "a/one.c b/one.c 1",
        "a/one.c b/one.c 9",
        "a/two.c b/two.c 1"
      ]
    );
  }

  /// Test that we can parse a diff emitted by git if a file's trailing
  /// newline is added.
  #[test]
  fn parse_diff_adding_newline_at_end_of_file() {
    let diff = r#"
--- main.c
+++ main.c
@@ -8,4 +8,4 @@ int main(int argc, char const* argv[])
   }
   printf("Hello world!");
   return 0;
-}
\\ No newline at end of file
+}"#;

    let mut parser = Parser::new(diff.as_bytes());
    let (src, dst) = parser.next_diff().unwrap().unwrap();
    assert_eq!(src.file, "main.c");
    assert_eq!(src.op, Op::Sub);
    assert_eq!(src.line, 8);
    assert_eq!(src.count, 4);

    assert_eq!(dst.file, "main.c");
    assert_eq!(dst.op, Op::Add);
    assert_eq!(dst.line, 8);
    assert_eq!(dst.count, 4);

    assert!(parser.next_diff().unwrap().is_none());
  }

  /// Test that we can parse a diff emitted by git if a file's trailing
  /// newline is removed.
  #[test]
  fn parse_diff_removing_newline_at_end_of_file() {
    let diff = r#"
--- main.c
+++ main.c
@@ -8,4 +8,4 @@ int main(int argc, char const* argv[])
   }
   printf("Hello world!");
   return 0;
-}
+}
\\ No newline at end of file"#;

    let mut parser = Parser::new(diff.as_bytes());
    let (src, dst) = parser.next_diff().unwrap().unwrap();
    assert_eq!(src.file, "main.c");
    assert_eq!(src.op, Op::Sub);
    assert_eq!(src.line, 8);
    assert_eq!(src.count, 4);

    assert_eq!(dst.file, "main.c");
    assert_eq!(dst.op, Op::Add);
    assert_eq!(dst.line, 8);
    assert_eq!(dst.count, 4);

    assert!(parser.next_diff().unwrap().is_none());
  }

  /// Test that we can parse a diff adding a file with a single line."""
  #[test]
  fn parse_diff_with_added_file_with_single_line() {
    let diff = r#"
--- /dev/null
+++ main.c
@@ -0,0 +1 @@
+main.c"#;

    let mut parser = Parser::new(diff.as_bytes());
    let (src, dst) = parser.next_diff().unwrap().unwrap();
    assert_eq!(src.file, "/dev/null");
    assert_eq!(src.op, Op::Sub);
    assert_eq!(src.line, 0);
    assert_eq!(src.count, 0);

    assert_eq!(dst.file, "main.c");
    assert_eq!(dst.op, Op::Add);
    assert_eq!(dst.line, 1);
    assert_eq!(dst.count, 1);

    assert!(parser.next_diff().unwrap().is_none());
  }

  /// Test that we can parse a diff removing a file with a single line.
  #[test]
  fn parse_diff_with_removed_file_with_single_line() {
    let diff = r#"
--- main.c
+++ /dev/null
@@ -1 +0,0 @@
-main.c"#;

    let mut parser = Parser::new(diff.as_bytes());
    let (src, dst) = parser.next_diff().unwrap().unwrap();
    assert_eq!(src.file, "main.c");
    assert_eq!(src.op, Op::Sub);
    assert_eq!(src.line, 1);
    assert_eq!(src.count, 1);

    assert_eq!(dst.file, "/dev/null");
    assert_eq!(dst.op, Op::Add);
    assert_eq!(dst.line, 0);
    assert_eq!(dst.count, 0);

    assert!(parser.next_diff().unwrap().is_none());
  }

  /// Verify that we can parse a diff containing an empty line.
  #[test]
  fn parse_diff_with_empty_line() {
    let diff = r#"
--- main.c
+++ main.c
@@ -1,6 +1,6 @@
 #include <stdio.h>
 
-int main(int argc, char const* argv[])
+int main(int argc, char* argv[])
 {
   if (argc > 1) {
     fprintf(stderr, "Too many arguments.\n");"#;

    let mut parser = Parser::new(diff.as_bytes());
    let (src, dst) = parser.next_diff().unwrap().unwrap();
    assert_eq!(src.file, "main.c");
    assert_eq!(src.op, Op::Sub);
    assert_eq!(src.line, 1);
    assert_eq!(src.count, 6);

    assert_eq!(dst.file, "main.c");
    assert_eq!(dst.op, Op::Add);
    assert_eq!(dst.line, 1);
    assert_eq!(dst.count, 6);

    assert!(parser.next_diff().unwrap().is_none());
  }

  /// Verify that hunk content which is not valid UTF-8 does not keep a
  /// diff from being reported.
  #[test]
  fn non_utf8_hunk_content() {
    let diff = b"--- main.c
+++ main.c
@@ -1 +1 @@
-\xff\xfe
+world
";

    let mut parser = Parser::new(diff.as_slice());
    let (src, _dst) = parser.next_diff().unwrap().unwrap();
    assert_eq!((src.file, src.line, src.count), ("main.c", 1, 1));
    assert!(parser.next_diff().unwrap().is_none());
  }

  /// Check that a file name that is not valid UTF-8 is reported as
  /// error.
  #[test]
  fn non_utf8_file_name() {
    let diff = b"--- main\xff.c
+++ main\xff.c
@@ -1 +1 @@
";

    let mut parser = Parser::new(diff.as_slice());
    let error = parser.next_diff().unwrap_err();
    assert!(error.to_string().contains("invalid UTF-8 in file name"));
  }
}
