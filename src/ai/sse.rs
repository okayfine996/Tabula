//! Splits a stream of server-sent events into the data of each event.
//!
//! Lines are found in the raw bytes and decoded when they are complete, so a character that is
//! split between two chunks is not damaged. Event names, ids and retry times are ignored: both
//! formats repeat the kind of event in the data, and requests are never sent again on their own.

const MAX_EVENT_BYTES: usize = 1024 * 1024;

/// An event, or a line without an end, is larger than 1 MiB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TooLarge;

#[derive(Debug, Default)]
pub(super) struct Decoder {
    line: Vec<u8>,
    data: Option<String>,
}

impl Decoder {
    /// Adds bytes and returns the data of the events that they complete.
    pub(super) fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, TooLarge> {
        let mut events = Vec::new();
        let mut rest = bytes;
        while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
            let (line, after) = rest.split_at(end);
            self.extend(line)?;
            events.extend(self.end_line());
            rest = after.get(1..).unwrap_or_default();
        }
        self.extend(rest)?;
        Ok(events)
    }

    /// The data of a last event that no empty line follows, as some servers send it.
    pub(super) fn finish(mut self) -> Option<String> {
        let ended = self.end_line();
        ended.or(self.data)
    }

    fn extend(&mut self, bytes: &[u8]) -> Result<(), TooLarge> {
        let held = self.line.len() + self.data.as_ref().map_or(0, String::len);
        if held.saturating_add(bytes.len()) > MAX_EVENT_BYTES {
            return Err(TooLarge);
        }
        self.line.extend_from_slice(bytes);
        Ok(())
    }

    fn end_line(&mut self) -> Option<String> {
        let bytes = std::mem::take(&mut self.line);
        let line = String::from_utf8_lossy(&bytes);
        let line = line.strip_suffix('\r').unwrap_or(&line);
        let line = line.strip_prefix('\u{feff}').unwrap_or(line);
        if line.is_empty() {
            return self.data.take();
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        if field == "data" {
            let value = value.strip_prefix(' ').unwrap_or(value);
            match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => self.data = Some(value.to_owned()),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\u{feff}: hello\r\nevent: a\r\ndata: 订单 1\r\n\r\ndata:two\ndata: \
                          lines\nid: 3\n\n\n\ndata\n\nretry: 10\n\ndata: last";

    fn all(chunks: &[&[u8]]) -> Result<Vec<String>, TooLarge> {
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        for chunk in chunks {
            events.extend(decoder.push(chunk)?);
        }
        events.extend(decoder.finish());
        Ok(events)
    }

    #[test]
    fn test_should_not_depend_on_how_the_bytes_are_split() {
        let expected = Ok(["订单 1", "two\nlines", "", "last"]
            .map(str::to_owned)
            .to_vec());
        let bytes = SAMPLE.as_bytes();
        assert_eq!(all(&[bytes]), expected);
        assert_eq!(all(&bytes.chunks(1).collect::<Vec<_>>()), expected);
        for at in 0..=bytes.len() {
            let (first, second) = bytes.split_at(at);
            assert_eq!(all(&[first, second]), expected, "split at {at}");
        }
    }

    #[test]
    fn test_should_stop_at_the_size_limit() {
        let part = vec![b'x'; MAX_EVENT_BYTES / 2];
        assert_eq!(all(&[&part, &part, b"x"]), Err(TooLarge));
        let mut lines = b"data: ".to_vec();
        lines.extend(&part);
        lines.push(b'\n');
        assert_eq!(all(&[&lines, &lines]), Err(TooLarge));
    }
}
