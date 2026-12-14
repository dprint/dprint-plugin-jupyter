use std::ops::Range;

/// Gets whether a semicolon ends the last statement of a cell's Python code,
/// which Jupyter uses to hide the value of the cell's last expression.
///
/// Like IPython, a semicolon after an indented statement doesn't count, since
/// the last statement is then a block, which has no value to hide.
pub fn has_trailing_semicolon(code: &str) -> bool {
  // most cells have no semicolon, which is quicker to find than the last token
  code.contains(';')
    && last_token(code).is_some_and(|token| token.is_top_level && code.as_bytes()[token.range.start] == b';')
}

/// Adds a semicolon after the last statement of the Python code, unless it's
/// indented or already has one.
///
/// Python formatters remove it since it does nothing in a Python file, so this
/// puts it back after formatting a cell that had one.
pub fn add_trailing_semicolon(code: &mut String) {
  if let Some(token) = last_token(code)
    && token.is_top_level
    && code.as_bytes()[token.range.start] != b';'
  {
    code.insert(token.range.end, ';');
  }
}

/// How deeply the replacement fields of f-strings may nest, which keeps this
/// from overflowing the stack. Python code nests them a few levels at most.
const MAX_NESTING: usize = 32;

struct Token {
  range: Range<usize>,
  /// Whether the logical line that the token is on isn't indented.
  is_top_level: bool,
}

#[derive(Clone, Copy, Default)]
struct StringKind {
  /// Braces hold replacement fields (f-strings and t-strings).
  is_formatted: bool,
}

/// Gets the last token of the code that isn't whitespace, a comment or a line
/// continuation, where a string is a single token.
///
/// This is `None` when the code has no tokens, or when it isn't valid Python
/// in a way that makes the tokens unclear (ex. an unterminated string).
fn last_token(code: &str) -> Option<Token> {
  let bytes = code.as_bytes();
  let mut last_token = None;
  let mut index = 0;
  let mut bracket_depth = 0usize;
  let mut is_line_start = true;
  let mut is_indented = false;
  let mut is_top_level = true;
  while let Some(&byte) = bytes.get(index) {
    index = match byte {
      b'\r' | b'\n' => {
        // a line break within brackets doesn't end the logical line
        if bracket_depth == 0 {
          is_line_start = true;
          is_indented = false;
        }
        index + 1
      }
      b' ' | b'\t' => {
        is_indented |= is_line_start;
        index + 1
      }
      // python resets the indentation at a form feed
      b'\x0c' => {
        is_indented &= !is_line_start;
        index + 1
      }
      b'#' => end_of_line(bytes, index),
      b'\\' => skip_line_continuation(bytes, index),
      _ => {
        if is_line_start {
          is_line_start = false;
          is_top_level = !is_indented;
        }
        let end = match byte {
          b'(' | b'[' | b'{' => {
            bracket_depth += 1;
            index + 1
          }
          b')' | b']' | b'}' => {
            bracket_depth = bracket_depth.saturating_sub(1);
            index + 1
          }
          _ => skip_token(bytes, index, 0)?,
        };
        last_token = Some(Token {
          range: index..end,
          is_top_level,
        });
        end
      }
    };
  }
  last_token
}

/// Skips a string, a name or a byte of any other token, and returns the index
/// after it.
fn skip_token(bytes: &[u8], index: usize, nesting: usize) -> Option<usize> {
  match bytes[index] {
    b'"' | b'\'' => skip_string(bytes, index, StringKind::default(), nesting),
    byte if is_name_byte(byte) => {
      let end = index + bytes[index..].iter().take_while(|byte| is_name_byte(**byte)).count();
      match bytes.get(end) {
        Some(b'"' | b'\'') => match string_prefix_kind(&bytes[index..end]) {
          Some(kind) => skip_string(bytes, end, kind, nesting),
          None => Some(end),
        },
        _ => Some(end),
      }
    }
    _ => Some(index + 1),
  }
}

/// Gets the kind of string that a prefix (ex. `rb`) starts, or `None` when it
/// isn't a string prefix.
fn string_prefix_kind(prefix: &[u8]) -> Option<StringKind> {
  let mut is_raw = false;
  let mut letter = None;
  for byte in prefix {
    match byte.to_ascii_lowercase() {
      b'r' if !is_raw => is_raw = true,
      prefix_letter @ (b'b' | b'f' | b't' | b'u') if letter.is_none() => letter = Some(prefix_letter),
      _ => return None,
    }
  }
  if is_raw && letter == Some(b'u') {
    return None;
  }
  Some(StringKind {
    is_formatted: matches!(letter, Some(b'f' | b't')),
  })
}

/// Skips the string that starts with the quote at the index, and returns the
/// index after it.
fn skip_string(bytes: &[u8], start: usize, kind: StringKind, nesting: usize) -> Option<usize> {
  let quote = bytes[start];
  let is_triple = bytes[start..].starts_with(&[quote; 3]);
  let mut index = start + if is_triple { 3 } else { 1 };
  loop {
    let byte = *bytes.get(index)?;
    index = match byte {
      // raw strings don't have escape sequences, but a backslash still keeps
      // the quote after it from ending the string
      b'\\' => skip_escape(bytes, index, kind),
      b'\r' | b'\n' if !is_triple => return None,
      _ if byte == quote => {
        if !is_triple {
          return Some(index + 1);
        }
        if bytes[index..].starts_with(&[quote; 3]) {
          return Some(index + 3);
        }
        index + 1
      }
      b'{' if kind.is_formatted => {
        if bytes.get(index + 1) == Some(&b'{') {
          index + 2
        } else {
          skip_replacement_field(bytes, index + 1, quote, is_triple, nesting + 1)?
        }
      }
      _ => index + 1,
    };
  }
}

/// Skips the backslash at the index and the character it escapes.
fn skip_escape(bytes: &[u8], index: usize, kind: StringKind) -> usize {
  match bytes.get(index + 1) {
    // a backslash doesn't escape the braces of an f-string (ex. `f"\{x}"` is a
    // backslash and a replacement field)
    Some(b'{' | b'}') if kind.is_formatted => index + 1,
    Some(b'\r') if bytes.get(index + 2) == Some(&b'\n') => index + 3,
    Some(_) => index + 2,
    None => index + 1,
  }
}

/// Skips a replacement field of an f-string from after its open brace, and
/// returns the index after its close brace.
///
/// Since Python 3.12, its expression may have comments and strings with the
/// same quotes as the f-string.
fn skip_replacement_field(bytes: &[u8], start: usize, quote: u8, is_triple: bool, nesting: usize) -> Option<usize> {
  if nesting > MAX_NESTING {
    return None;
  }
  let mut index = start;
  let mut bracket_depth = 0usize;
  loop {
    let byte = *bytes.get(index)?;
    index = match byte {
      b'(' | b'[' | b'{' => {
        bracket_depth += 1;
        index + 1
      }
      b')' | b']' => {
        bracket_depth = bracket_depth.saturating_sub(1);
        index + 1
      }
      b'}' if bracket_depth == 0 => return Some(index + 1),
      b'}' => {
        bracket_depth -= 1;
        index + 1
      }
      b':' if bracket_depth == 0 => return skip_format_spec(bytes, index + 1, quote, is_triple, nesting),
      b'#' => end_of_line(bytes, index),
      _ => skip_token(bytes, index, nesting)?,
    };
  }
}

/// Skips the format specifier of a replacement field from after its colon, and
/// returns the index after the field's close brace.
///
/// It's text, other than the replacement fields that it may have (ex.
/// `f"{x:{width}}"`), so `#` and other quotes are part of it (ex.
/// `f"{x:'^#10x}"`).
fn skip_format_spec(bytes: &[u8], start: usize, quote: u8, is_triple: bool, nesting: usize) -> Option<usize> {
  let mut index = start;
  loop {
    let byte = *bytes.get(index)?;
    index = match byte {
      b'\\' => skip_escape(bytes, index, StringKind { is_formatted: true }),
      b'{' => skip_replacement_field(bytes, index + 1, quote, is_triple, nesting + 1)?,
      b'}' => return Some(index + 1),
      // the f-string ends before the field does
      b'\r' | b'\n' if !is_triple => return None,
      _ if byte == quote && (!is_triple || bytes[index..].starts_with(&[quote; 3])) => return None,
      _ => index + 1,
    };
  }
}

/// Skips a backslash, along with the line break after it when it's a line
/// continuation.
fn skip_line_continuation(bytes: &[u8], index: usize) -> usize {
  match bytes.get(index + 1) {
    Some(b'\r') if bytes.get(index + 2) == Some(&b'\n') => index + 3,
    Some(b'\r' | b'\n') => index + 2,
    _ => index + 1,
  }
}

fn end_of_line(bytes: &[u8], index: usize) -> usize {
  bytes[index..]
    .iter()
    .position(|byte| matches!(byte, b'\r' | b'\n'))
    .map_or(bytes.len(), |position| index + position)
}

fn is_name_byte(byte: u8) -> bool {
  // the bytes of non-ascii characters are part of names, which keeps those
  // characters whole
  byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

#[cfg(test)]
mod test {
  use super::*;

  #[test]
  fn finds_trailing_semicolon() {
    for code in [
      "x;",
      "x ;",
      "x;  # comment",
      "x;\n# comment\n",
      "x;\n\n",
      "x;\r\n",
      "import x\nx.y();",
      "a = 1; b;",
      "plt.plot(\n    x\n);",
      "plt.plot(\n    x  # comment\n)  ;  # comment",
      "x = 1 + \\\n    2;",
      "x = 1 + \\\r\n    2;",
      // the last statement is a block, but IPython counts the semicolon since
      // it's at the end of the logical line that starts the block
      "for i in x: print(i);",
      "if x:\n    y\nz;",
      "if x:\n    y\n\x0cz;",
      "x = 'a;' ;",
      "x = \"\"\"\n;\n\"\"\";",
      "x = '''a\"b''';",
      "x = \"a\\\\\";",
      "x = r\"a\\\"\";",
      "x = Rb'\\d';",
      "x = f\"{x}\";",
      "x = F'{x}';",
      "x = t\"{x}\";",
      // since python 3.12, the expression of a replacement field can have
      // comments and strings with the f-string's quotes
      "x = f\"{d[\"#\"]}\";",
      "x = f\"{f\"{x}\"}\";",
      "x = f\"\"\"{\n  x  # comment \"\n}\"\"\";",
      // the format specifier is text
      "x = f\"{x:#x}\";",
      "x = f\"{x:'^10}\";",
      "x = f'{x:\"^10}';",
      "x = f\"{x:\\\"^10}\";",
      "x = f\"{x:{width}.{precision}f}\";",
      "x = f\"{x!r:>{width}}\";",
      "x = f\"{a!=b}\";",
      "x = f\"{ {'a': 1}['a'] }\";",
      "x = f\"{(lambda y: y)(1)}\";",
      "x = f\"{{}}#\";",
      "x = f\"\\{d[\"#\"]}\";",
      "\u{00f1} = '\u{00e9}';",
      "plt.plot(x,\n         y);",
      "x = f\"{{\";",
      "x = 'a\\\r\nb';",
      "if x:\n    y\n    \x0cz;",
      "x = f\"{ {'k': 1}[\"#\"] }\";",
      "x = t\"{d[\"#\"]}\";",
    ] {
      assert!(has_trailing_semicolon(code), "{:?}", code);
    }
  }

  #[test]
  fn finds_no_trailing_semicolon() {
    for code in [
      "",
      "x",
      "# x;",
      "x  # comment;",
      "x = ';'",
      "x = \";\"",
      "x = \"a\\\";\"",
      "x = \"\"\"\n;\n\"\"\"",
      "x = f\"{x};\"",
      "x = f\"{d[\";\"]}\"",
      "x = f\"{x:;}\"",
      "x = f\"{x:{y};}\"",
      "x = f\"\"\"{x:\"\"};\"\"\"",
      "if x:\n    y;",
      "if x:\n    y;\n# comment\n",
      "if x:\r\n    y;\r\n",
      "if x:\n\x0c    y;",
      "def f():\n    return (\n        1\n    );",
      // not valid python
      "x = 'a;",
      "x = 'a;\n;",
      "x = f\"{x;",
      "x = f\"{x:\";",
    ] {
      assert!(!has_trailing_semicolon(code), "{:?}", code);
    }
  }

  #[test]
  fn adds_trailing_semicolon() {
    for (code, expected) in [
      ("x", "x;"),
      ("x  # comment", "x;  # comment"),
      ("x\n# comment", "x;\n# comment"),
      ("import x\n\nx.y()", "import x\n\nx.y();"),
      ("plt.plot(\n    x,\n)", "plt.plot(\n    x,\n);"),
      ("x = \"a;\"", "x = \"a;\";"),
      ("x = f\"{d[\"#\"]}\"  # comment", "x = f\"{d[\"#\"]}\";  # comment"),
    ] {
      assert_eq!(with_trailing_semicolon(code), expected, "{:?}", code);
    }

    for code in [
      "",
      "# comment",
      "x;",
      "x;  # comment",
      "for i in x:\n    print(i)",
      "if x:\n    y\n",
      "x = 'a",
    ] {
      assert_eq!(with_trailing_semicolon(code), code, "{:?}", code);
    }
  }

  #[test]
  fn handles_any_text() {
    let texts = [
      "x = f\"{d[\"#\"]}\";  # comment\n",
      "x = rf'''{x:{y}\\'}''' \\\r\n;",
      "f\"{x:\"\"\"}\"\"\"",
      "\u{00e9}\"\\\u{00e9}\"{\u{00f1}",
    ];
    for text in texts {
      for (index, _) in text.char_indices().chain([(text.len(), ' ')]) {
        for code in [&text[..index], &text[index..]] {
          has_trailing_semicolon(code);
          let len = with_trailing_semicolon(code).len();
          assert!(len == code.len() || len == code.len() + 1, "{:?}", code);
        }
      }
    }

    // nested too deeply to check
    let code = format!("{};", "f\"{".repeat(10_000));
    assert!(!has_trailing_semicolon(&code));
    assert_eq!(with_trailing_semicolon(&code), code);
  }

  fn with_trailing_semicolon(code: &str) -> String {
    let mut code = code.to_string();
    add_trailing_semicolon(&mut code);
    code
  }
}
