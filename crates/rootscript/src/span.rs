//! Byte spans and line/column mapping.

/// A half-open byte range into a source string.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        debug_assert!(start <= end);
        Span { start, end }
    }

    /// The smallest span covering both `self` and `other`.
    pub fn to(self, other: Span) -> Span {
        Span { start: self.start.min(other.start), end: self.end.max(other.end) }
    }

    pub fn len(self) -> usize {
        self.end - self.start
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// Whether `offset` lies inside the span. The end is inclusive so that a
    /// cursor sitting directly after a token still counts as "on" it.
    pub fn touches(self, offset: usize) -> bool {
        self.start <= offset && offset <= self.end
    }
}

/// A zero-based line/column position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    /// Zero-based line.
    pub line: usize,
    /// Zero-based column counted in Unicode scalar values (what a person sees).
    pub column: usize,
    /// Zero-based column counted in UTF-16 code units (what LSP uses).
    pub utf16: usize,
}

/// Maps byte offsets to lines and columns and back.
#[derive(Clone, Debug)]
pub struct LineIndex {
    /// Byte offset at which each line starts. Always has at least one entry.
    starts: Vec<usize>,
    len: usize,
}

impl LineIndex {
    pub fn new(source: &str) -> Self {
        let mut starts = vec![0];
        for (i, b) in source.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        LineIndex { starts, len: source.len() }
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    /// Zero-based line containing `offset`.
    pub fn line_of(&self, offset: usize) -> usize {
        match self.starts.binary_search(&offset) {
            Ok(line) => line,
            Err(next) => next - 1,
        }
    }

    /// Byte offset of the first character of `line`.
    pub fn line_start(&self, line: usize) -> usize {
        self.starts.get(line).copied().unwrap_or(self.len)
    }

    /// Byte range of `line` excluding its line terminator.
    pub fn line_span(&self, source: &str, line: usize) -> Span {
        let start = self.line_start(line);
        let mut end = self.starts.get(line + 1).map(|next| next - 1).unwrap_or(self.len);
        if end > start && source.as_bytes().get(end - 1) == Some(&b'\r') {
            end -= 1;
        }
        Span { start, end: end.max(start) }
    }

    /// The line and column of `offset`. An offset past the end, or one
    /// that falls inside a multi-byte character, is moved back to the
    /// nearest valid position.
    pub fn position(&self, source: &str, offset: usize) -> Position {
        let mut offset = offset.min(source.len());
        while !source.is_char_boundary(offset) {
            offset -= 1;
        }
        let line = self.line_of(offset);
        let prefix = &source[self.line_start(line)..offset];
        Position {
            line,
            column: prefix.chars().count(),
            utf16: prefix.chars().map(char::len_utf16).sum(),
        }
    }

    /// Converts a zero-based line and UTF-16 column (an LSP position) to a
    /// byte offset, clamping to the end of the line.
    pub fn offset_utf16(&self, source: &str, line: usize, utf16: usize) -> usize {
        if line >= self.starts.len() {
            return source.len();
        }
        let span = self.line_span(source, line);
        let mut units = 0;
        for (i, ch) in source[span.start..span.end].char_indices() {
            if units >= utf16 {
                return span.start + i;
            }
            units += ch.len_utf16();
        }
        span.end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_offsets_both_ways() {
        let src = "ab\r\ncé🚀d\nlast";
        let index = LineIndex::new(src);
        assert_eq!(index.line_count(), 3);
        assert_eq!(index.line_span(src, 0), Span::new(0, 2));
        let d = src.find('d').unwrap();
        let pos = index.position(src, d);
        assert_eq!((pos.line, pos.column, pos.utf16), (1, 3, 4));
        assert_eq!(index.offset_utf16(src, 1, 4), d);
        assert_eq!(index.offset_utf16(src, 1, 99), index.line_span(src, 1).end);
        assert_eq!(index.offset_utf16(src, 9, 0), src.len());
        assert_eq!(index.line_of(src.len()), 2);
        // Inside the two-byte `é`, and past the end.
        let e = src.find('é').unwrap();
        assert_eq!(index.position(src, e + 1), index.position(src, e));
        assert_eq!(index.position(src, usize::MAX).line, 2);
    }
}
