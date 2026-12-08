// Copyright (C) 2022-2026 Daniel Mueller <deso@posteo.net>
// SPDX-License-Identifier: GPL-3.0-or-later

//! A module for parsing diffs.

use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result as IoResult;
use std::rc::Rc;
use std::str::FromStr;

use crate::lines::Lines;


/// Check whether a line starts with a character that indicates a line
/// outside of the actual diff.
fn is_no_diff_line(line: &str) -> bool {
  line
    .as_bytes()
    .first()
    .is_some_and(|byte| !matches!(byte, b'+' | b'-' | b' '))
}


/// Check whether a line belongs to a hunk, as opposed to describing
/// the diff around it.
fn is_diff_line(line: &str) -> bool {
  // Aside from '+' and '-' we have a "continuation" character ('\') in
  // here which essentially just indicates a line that is being ignored.
  // This character is used (in conjunction with the string "No newline
  // at end of file") to indicate that a newline symbol at the end of a
  // file is added or removed, for instance.
  matches!(line.as_bytes().first(), Some(b'+' | b'-' | b' ' | b'\\'))
}


/// Extract the file name from a header line that starts with `prefix`.
fn parse_file_name<'s>(line: &'s str, prefix: &str) -> Option<&'s str> {
  let rest = line.strip_prefix(prefix)?.trim_start_matches([' ', '\t']);
  let file = match rest.find([' ', '\t']) {
    Some(index) => &rest[..index],
    None => rest,
  };
  (!file.is_empty()).then_some(file)
}


/// Check whether the text consists of one or more ASCII digits.
fn is_numeric(text: &str) -> bool {
  !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}


/// One side of a hunk header: the operation it announces, the line it
/// starts at, and the number of lines it covers, which a single line
/// may leave out.
type HunkRange<'a> = (Op, &'a str, Option<&'a str>);


/// Split a hunk range such as "-123,45" into its operation, start
/// line, and optional line count.
fn parse_range(range: &str) -> Option<HunkRange<'_>> {
  let (op, rest) = match range.as_bytes().first()? {
    b'+' => (Op::Add, &range[1..]),
    b'-' => (Op::Sub, &range[1..]),
    _ => return None,
  };
  let (start, count) = match rest.split_once(',') {
    Some((start, count)) => (start, Some(count)),
    None => (rest, None),
  };
  let valid = is_numeric(start) && count.is_none_or(is_numeric);
  valid.then_some((op, start, count))
}


/// Split a hunk header such as "@@ -1,2 +3,4 @@" into the ranges of
/// the source and the destination file.
fn parse_hunk_header(line: &str) -> Option<(&str, &str)> {
  let rest = line.strip_prefix("@@ ")?;
  let (src_range, rest) = rest.split_once(' ')?;
  let (dst_range, rest) = rest.split_once(' ')?;

  let terminated = rest.starts_with("@@");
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
#[derive(Debug)]
pub struct File {
  /// The file the diff belongs to.
  pub file: Rc<String>,
  /// Whether the diff adds or removes lines.
  pub op: Op,
  /// The start line of the diff.
  pub line: usize,
  /// The number of lines in the diff.
  pub count: usize,
}


/// An enumeration of all the states our parser can be in.
#[derive(Clone, Debug)]
enum State {
  /// The state when we expect a new file to start.
  Start,
  /// The state after we parsed the source file header part.
  Src { src: Rc<String> },
  /// The state after we parsed the destination file header part.
  Dst { src: Rc<String>, dst: Rc<String> },
  /// The state after we parsed the entire header.
  Hdr { src: Rc<String>, dst: Rc<String> },
}

impl State {
  /// A helper function advancing `self` to another state.
  fn advance(&mut self, state: State) -> Option<IoResult<()>> {
    *self = state;
    Some(Ok(()))
  }

  /// Try parsing a line containing information about the changed lines.
  fn parse_head(
    &mut self,
    diffs: &mut Vec<(File, File)>,
    line: &str,
    src: Rc<String>,
    dst: Rc<String>,
  ) -> Option<IoResult<()>> {
    let (src_range, dst_range) = parse_hunk_header(line)?;
    let (op_src, start_src, count_src) = parse_range(src_range)?;
    let (op_dst, start_dst, count_dst) = parse_range(dst_range)?;

    let mut parse = || -> IoResult<()> {
      let src_file = File {
        file: src.clone(),
        op: op_src,
        line: start_src.parse().map_err(|error| {
          invalid_data(format!(
            r#"failed to parse start line number in line: "{line}": {error}"#
          ))
        })?,
        // Because a diff header might not contain counts if only a
        // single line is affected, we provide the default "1" here.
        count: count_src.unwrap_or("1").parse().map_err(|error| {
          invalid_data(format!(
            r#"failed to parse line count in line: "{line}": {error}"#
          ))
        })?,
      };
      let dst_file = File {
        file: dst.clone(),
        op: op_dst,
        line: start_dst.parse().map_err(|error| {
          invalid_data(format!(
            r#"failed to parse start line number in line: "{line}": {error}"#
          ))
        })?,
        count: count_dst.unwrap_or("1").parse().map_err(|error| {
          invalid_data(format!(
            r#"failed to parse line count in line: "{line}": {error}"#
          ))
        })?,
      };
      diffs.push((src_file, dst_file));
      Ok(())
    };


    if let Err(error) = parse() {
      return Some(Err(error))
    }
    self.advance(Self::Hdr { src, dst })
  }

  /// Try parsing a line containing the source file.
  fn parse_src(&mut self, line: &str) -> Option<IoResult<()>> {
    let src = parse_file_name(line, "---")?;

    self.advance(Self::Src {
      src: Rc::new(src.to_owned()),
    })
  }

  /// Try parsing a line containing the destination file.
  fn parse_dst(&mut self, line: &str, src: Rc<String>) -> Option<IoResult<()>> {
    let dst = parse_file_name(line, "+++")?;

    self.advance(Self::Dst {
      src,
      dst: Rc::new(dst.to_owned()),
    })
  }

  /// Try matching a line that contains no actual diff.
  fn match_no_diff(&mut self, line: &str) -> Option<IoResult<()>> {
    is_no_diff_line(line).then_some(Ok(()))
  }

  /// Try matching an actual diff line.
  fn match_diff(&mut self, line: &str) -> Option<IoResult<()>> {
    is_diff_line(line).then_some(Ok(()))
  }

  /// Try matching a line not from an actual diff that indicates the
  /// start of a new file.
  fn restart(&mut self, line: &str) -> Option<IoResult<()>> {
    is_no_diff_line(line).then_some(())?;
    self.advance(Self::Start)
  }

  fn parse(&mut self, diffs: &mut Vec<(File, File)>, line: &str) -> IoResult<()> {
    /// Check and evaluate the result of a parser function.
    macro_rules! check {
      ($result:expr) => {
        match $result {
          // The parser did not match. Continue with the next one.
          None => (),
          // The parser matched and then either continued parsing
          // successfully or produced an error. Short circuit in both cases
          // to bubble up the result.
          Some(result) => return result,
        }
      };
    }

    // This clone is a mere bump of two `Rc` counts, at most.
    match self.clone() {
      State::Start => {
        check!(self.parse_src(line));
        check!(self.match_no_diff(line));
      },
      State::Src { src } => {
        check!(self.parse_dst(line, src));
      },
      State::Dst { src, dst } => {
        check!(self.parse_head(diffs, line, src, dst));
      },
      State::Hdr { src, dst } => {
        check!(self.match_diff(line));
        check!(self.parse_head(diffs, line, src, dst));
        check!(self.restart(line));
      },
    };

    Err(invalid_data(format!(
      r#"encountered unexpected line: "{line}" (state: {self:?})"#
    )))
  }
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
  diffs: Vec<(File, File)>,
}

impl<R: Read> Parser<R> {
  /// Create a new `Parser` object that reads its diff from `reader`.
  #[inline]
  pub fn new(reader: R) -> Self {
    Self {
      lines: Lines::new(reader),
      state: State::Start,
      diffs: Vec::new(),
    }
  }

  /// Read and parse the entire diff.
  pub fn parse(&mut self) -> IoResult<()> {
    while let Some(line) = self.lines.next_line()? {
      let line = str::from_utf8(line)
        .map_err(|error| invalid_data(format!("encountered invalid UTF-8 in line: {error}")))?;
      // We simply ignore any empty lines and do not even hand them into
      // the state for further consideration because they cannot change
      // anything.
      if !line.is_empty() {
        let () = self.state.parse(&mut self.diffs, line)?;
      }
    }

    Ok(())
  }

  /// Retrieve all found diffs.
  pub fn diffs(&self) -> &[(File, File)] {
    &self.diffs
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  use std::ops::Deref as _;


  /// Verify that we can recognize a line as being outside of an actual
  /// diff correctly.
  #[test]
  fn no_diff_line_detection() {
    assert!(is_no_diff_line("@@ -1 +1 @@"));
    assert!(is_no_diff_line("\\ No newline at end of file"));
    assert!(is_no_diff_line("\t"));
    assert!(is_no_diff_line("\u{a0}"));

    assert!(!is_no_diff_line("+added"));
    assert!(!is_no_diff_line("-removed"));
    assert!(!is_no_diff_line(" context"));
    assert!(!is_no_diff_line(""));
  }

  /// Verify that hunk content is told apart from lines describing it.
  #[test]
  fn diff_line_detection() {
    assert!(is_diff_line("+added"));
    assert!(is_diff_line("-removed"));
    assert!(is_diff_line(" context"));
    assert!(is_diff_line("\\ No newline at end of file"));

    assert!(!is_diff_line("@@ -1,2 +3,4 @@"));
    assert!(!is_diff_line("diff --git a/main.c b/main.c"));
    assert!(!is_diff_line(""));
  }

  /// Check that we can parse a header line containing a file name.
  #[test]
  fn file_name_parsing() {
    assert_eq!(parse_file_name("--- main.c", "---"), Some("main.c"));
    assert_eq!(parse_file_name("+++/dev/null", "+++"), Some("/dev/null"));
    assert_eq!(parse_file_name("+++\tmain.c", "+++"), Some("main.c"));
    assert_eq!(
      parse_file_name("--- main.c timestamp", "---"),
      Some("main.c")
    );

    assert_eq!(parse_file_name("---", "---"), None);
    assert_eq!(parse_file_name("---   ", "---"), None);
    assert_eq!(parse_file_name("+++ main.c", "---"), None);
  }

  /// Test that we can correctly detect a numeric value.
  #[test]
  fn numeric_text_detection() {
    assert!(is_numeric("0"));
    assert!(is_numeric("42"));

    assert!(!is_numeric(""));
    assert!(!is_numeric("+42"));
    assert!(!is_numeric("4.2"));
    // Non-ASCII digits are not accepted.
    assert!(!is_numeric("\u{0661}"));
  }

  /// Make sure that a hunk range can be split up correctly.
  #[test]
  fn hunk_range_parsing() {
    assert_eq!(parse_range("-6,6"), Some((Op::Sub, "6", Some("6"))));
    assert_eq!(parse_range("+1"), Some((Op::Add, "1", None)));
    assert_eq!(parse_range("-0,0"), Some((Op::Sub, "0", Some("0"))));

    assert_eq!(parse_range(""), None);
    assert_eq!(parse_range("*1,2"), None);
    assert_eq!(parse_range("-x,2"), None);
    assert_eq!(parse_range("-1,"), None);
    assert_eq!(parse_range("-1,2,3"), None);
  }

  /// Make sure a hunk header can be split into the ranges of both
  /// sides of the change.
  #[test]
  fn hunk_header_parsing() {
    assert_eq!(parse_hunk_header("@@ -1,2 +3,4 @@"), Some(("-1,2", "+3,4")));
    assert_eq!(
      parse_hunk_header("@@ -1 +1 @@ int main(void)"),
      Some(("-1", "+1"))
    );

    assert_eq!(parse_hunk_header("@@ -1,2 +3,4"), None);
    assert_eq!(parse_hunk_header("@ -1,2 +3,4 @@"), None);
    assert_eq!(parse_hunk_header("--- main.c"), None);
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
    let () = parser.parse().unwrap();

    let diffs = parser.diffs();
    assert_eq!(diffs.len(), 1);

    let (src, dst) = &diffs[0];
    assert_eq!(src.file.deref(), "main.c");
    assert_eq!(src.op, Op::Sub);
    assert_eq!(src.line, 6);
    assert_eq!(src.count, 6);

    assert_eq!(dst.file.deref(), "main.c");
    assert_eq!(dst.op, Op::Add);
    assert_eq!(dst.line, 6);
    assert_eq!(dst.count, 6);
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
    let () = parser.parse().unwrap();

    let diffs = parser.diffs();
    assert_eq!(diffs.len(), 1);

    let (src, dst) = &diffs[0];
    assert_eq!(src.file.deref(), "main.c");
    assert_eq!(src.op, Op::Sub);
    assert_eq!(src.line, 8);
    assert_eq!(src.count, 4);

    assert_eq!(dst.file.deref(), "main.c");
    assert_eq!(dst.op, Op::Add);
    assert_eq!(dst.line, 8);
    assert_eq!(dst.count, 4);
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
    let () = parser.parse().unwrap();

    let diffs = parser.diffs();
    assert_eq!(diffs.len(), 1);

    let (src, dst) = &diffs[0];
    assert_eq!(src.file.deref(), "main.c");
    assert_eq!(src.op, Op::Sub);
    assert_eq!(src.line, 8);
    assert_eq!(src.count, 4);

    assert_eq!(dst.file.deref(), "main.c");
    assert_eq!(dst.op, Op::Add);
    assert_eq!(dst.line, 8);
    assert_eq!(dst.count, 4);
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
    let () = parser.parse().unwrap();

    let diffs = parser.diffs();
    assert_eq!(diffs.len(), 1);

    let (src, dst) = &diffs[0];
    assert_eq!(src.file.deref(), "/dev/null");
    assert_eq!(src.op, Op::Sub);
    assert_eq!(src.line, 0);
    assert_eq!(src.count, 0);

    assert_eq!(dst.file.deref(), "main.c");
    assert_eq!(dst.op, Op::Add);
    assert_eq!(dst.line, 1);
    assert_eq!(dst.count, 1);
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
    let () = parser.parse().unwrap();

    let diffs = parser.diffs();
    assert_eq!(diffs.len(), 1);

    let (src, dst) = &diffs[0];
    assert_eq!(src.file.deref(), "main.c");
    assert_eq!(src.op, Op::Sub);
    assert_eq!(src.line, 1);
    assert_eq!(src.count, 1);

    assert_eq!(dst.file.deref(), "/dev/null");
    assert_eq!(dst.op, Op::Add);
    assert_eq!(dst.line, 0);
    assert_eq!(dst.count, 0);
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
    let () = parser.parse().unwrap();

    let diffs = parser.diffs();
    assert_eq!(diffs.len(), 1);

    let (src, dst) = &diffs[0];
    assert_eq!(src.file.deref(), "main.c");
    assert_eq!(src.op, Op::Sub);
    assert_eq!(src.line, 1);
    assert_eq!(src.count, 6);

    assert_eq!(dst.file.deref(), "main.c");
    assert_eq!(dst.op, Op::Add);
    assert_eq!(dst.line, 1);
    assert_eq!(dst.count, 6);
  }
}
