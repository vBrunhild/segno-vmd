//! Splits the input of the request socket into lines.

use std::io::{self, Read};

/// The longest accepted request line, without `\n`.
pub const MAX_LINE: usize = 4096;

#[derive(PartialEq, Eq, Debug)]
pub enum Line {
    Complete(Vec<u8>),
    TooLong,
    End,
}

pub struct LineReader<R: Read> {
    reader: R,
    buffer: Vec<u8>,
    ended: bool,
}

impl<R: Read> LineReader<R> {
    pub const fn new(reader: R) -> Self {
        Self {
            reader,
            buffer: Vec::new(),
            ended: false,
        }
    }

    pub fn buffered_line(&mut self) -> Option<Line> {
        match self.buffer.iter().position(|&byte| byte == b'\n') {
            Some(length) if length <= MAX_LINE => {
                let mut line: Vec<u8> = self.buffer.drain(..=length).collect();
                line.pop();
                Some(Line::Complete(line))
            }
            Some(_) => Some(Line::TooLong),
            None if self.buffer.len() > MAX_LINE => Some(Line::TooLong),
            // A partial last line is not a request.
            None if self.ended => Some(Line::End),
            None => None,
        }
    }

    pub fn fill(&mut self) -> io::Result<()> {
        let mut chunk = [0; MAX_LINE];

        let count = loop {
            match self.reader.read(&mut chunk) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                result => break result?,
            }
        };

        self.ended = count == 0;
        self.buffer.extend_from_slice(&chunk[..count]);

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives one chunk per read and counts the reads.
    struct Chunks {
        chunks: Vec<Vec<u8>>,
        reads: usize,
    }

    impl Read for Chunks {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            if self.chunks.is_empty() {
                return Ok(0);
            }
            let chunk = &mut self.chunks[0];
            let count = chunk.len().min(buffer.len());
            buffer[..count].copy_from_slice(&chunk[..count]);
            chunk.drain(..count);
            if chunk.is_empty() {
                self.chunks.remove(0);
            }
            Ok(count)
        }
    }

    fn reader(chunks: &[&[u8]]) -> LineReader<Chunks> {
        LineReader::new(Chunks {
            chunks: chunks.iter().map(|chunk| chunk.to_vec()).collect(),
            reads: 0,
        })
    }

    fn complete(text: &str) -> Line {
        Line::Complete(text.as_bytes().to_vec())
    }

    #[test]
    fn two_lines_in_one_read() {
        let mut lines = reader(&[b"a\nb\n"]);
        lines.fill().unwrap();
        assert_eq!(lines.buffered_line(), Some(complete("a")));
        assert_eq!(lines.buffered_line(), Some(complete("b")));
        assert_eq!(lines.buffered_line(), None);
        assert_eq!(lines.reader.reads, 1);
    }

    #[test]
    fn a_split_line_is_joined() {
        let mut lines = reader(&[b"ab", b"c\n"]);
        lines.fill().unwrap();
        assert_eq!(lines.buffered_line(), None);
        assert_eq!(lines.buffered_line(), None);
        assert_eq!(lines.reader.reads, 1);
        lines.fill().unwrap();
        assert_eq!(lines.buffered_line(), Some(complete("abc")));
    }

    fn read_all(input: &[u8]) -> Line {
        let mut lines = reader(&[input]);
        loop {
            if let Some(line) = lines.buffered_line() {
                return line;
            }
            lines.fill().unwrap();
        }
    }

    #[test]
    fn a_line_of_the_limit_is_accepted() {
        let mut input = vec![b'a'; MAX_LINE];
        input.push(b'\n');
        assert_eq!(read_all(&input), Line::Complete(vec![b'a'; MAX_LINE]));
    }

    #[test]
    fn a_line_over_the_limit_is_too_long() {
        let mut input = vec![b'a'; MAX_LINE + 1];
        input.push(b'\n');
        assert_eq!(read_all(&input), Line::TooLong);
        assert_eq!(read_all(&vec![b'a'; MAX_LINE + 1]), Line::TooLong);
    }

    #[test]
    fn a_partial_last_line_is_the_end() {
        assert_eq!(read_all(b"abc"), Line::End);
        assert_eq!(read_all(b""), Line::End);
    }

    struct InterruptedOnce {
        interrupted: bool,
    }

    impl Read for InterruptedOnce {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if !self.interrupted {
                self.interrupted = true;
                return Err(io::ErrorKind::Interrupted.into());
            }

            buffer[..2].copy_from_slice(b"a\n");
            Ok(2)
        }
    }

    #[test]
    fn an_interrupted_read_is_repeated() {
        let mut lines = LineReader::new(InterruptedOnce { interrupted: false });
        lines.fill().unwrap();
        assert_eq!(lines.buffered_line(), Some(complete("a")));
    }
}
