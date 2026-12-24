//! Splits pty output into plain data and the OSC 777 markers the rcfile prints
//! (`ESC ] 777 ; rb-… BEL`). Markers can arrive split across chunks, so an incomplete one at
//! the end of a chunk is held back until the rest arrives.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Marker {
    Ready,
    Start { run_id: String },
    Done { run_id: String, exit_code: i32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    Data(Vec<u8>),
    Marker(Marker),
}

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
const PREFIX: &[u8] = b"\x1b]777;";
/// Longer than any of our markers. An unterminated OSC 777 longer than this isn't ours, so it
/// is passed through instead of being held back forever.
const MAX_MARKER_LENGTH: usize = 128;

#[derive(Default)]
pub struct MarkerParser {
    carry: Vec<u8>,
}

impl MarkerParser {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Piece> {
        let mut text = std::mem::take(&mut self.carry);
        text.extend_from_slice(chunk);
        let mut pieces = Vec::new();

        let mut emitted = 0;
        let mut search_from = 0;
        let mut end = text.len();
        while let Some(start) = find(&text, PREFIX, search_from) {
            let body = start + PREFIX.len();
            let Some(close) = text[body..]
                .iter()
                .position(|b| matches!(*b, BEL | ESC))
                .map(|at| body + at)
            else {
                if text.len() - start <= MAX_MARKER_LENGTH {
                    end = start;
                }
                break;
            };
            // Our markers end in BEL. An ESC first means another program's sequence (ended by
            // ST `ESC \`, or cut off), which must not swallow a marker that follows it.
            if text[close] == ESC {
                search_from = close;
                continue;
            }
            // Other programs may use OSC 777 too; only our markers are taken out.
            if let Some(marker) = parse_marker(&text[body..close]) {
                push_data(&mut pieces, &text[emitted..start]);
                pieces.push(Piece::Marker(marker));
                emitted = close + 1;
            }
            search_from = close + 1;
        }

        if end == text.len() {
            end -= partial_prefix_length(&text[emitted..]);
        }
        push_data(&mut pieces, &text[emitted..end]);
        self.carry = text[end..].to_vec();
        pieces
    }

    /// Returns whatever is still held back, as plain data. For when the stream ends.
    pub fn flush(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.carry)
    }
}

fn push_data(pieces: &mut Vec<Piece>, data: &[u8]) {
    if !data.is_empty() {
        pieces.push(Piece::Data(data.to_vec()));
    }
}

fn find(text: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    text.get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|at| from + at)
}

/// How many bytes at the end of `text` could start a marker.
fn partial_prefix_length(text: &[u8]) -> usize {
    (1..PREFIX.len())
        .rev()
        .find(|length| *length <= text.len() && text.ends_with(&PREFIX[..*length]))
        .unwrap_or(0)
}

fn parse_marker(payload: &[u8]) -> Option<Marker> {
    let payload = std::str::from_utf8(payload).ok()?;
    let parts: Vec<&str> = payload.split(';').collect();
    match parts[..] {
        ["rb-ready"] => Some(Marker::Ready),
        ["rb-start", run_id] if !run_id.is_empty() => Some(Marker::Start {
            run_id: run_id.into(),
        }),
        ["rb-done", run_id, code]
            if !run_id.is_empty() && code.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Some(Marker::Done {
                run_id: run_id.into(),
                exit_code: code.parse().ok()?,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DONE: &[u8] = b"\x1b]777;rb-done;abcd1234;2\x07";
    const STREAM: &[u8] = b"rc noise\x1b]777;rb-ready\x07\x1b]777;rb-start;abcd1234\x07hello\r\n\x1b]777;rb-done;abcd1234;2\x07after";

    fn data(text: &[u8]) -> Piece {
        Piece::Data(text.to_vec())
    }
    fn done() -> Piece {
        Piece::Marker(Marker::Done {
            run_id: "abcd1234".into(),
            exit_code: 2,
        })
    }
    fn expected() -> Vec<Piece> {
        vec![
            data(b"rc noise"),
            Piece::Marker(Marker::Ready),
            Piece::Marker(Marker::Start {
                run_id: "abcd1234".into(),
            }),
            data(b"hello\r\n"),
            done(),
            data(b"after"),
        ]
    }

    /// Feeds the chunks and joins adjacent data, since how data is split doesn't matter.
    fn parse_all<'a>(chunks: impl IntoIterator<Item = &'a [u8]>) -> Vec<Piece> {
        let mut parser = MarkerParser::default();
        let mut out: Vec<Piece> = Vec::new();
        for piece in chunks.into_iter().flat_map(|chunk| parser.push(chunk)) {
            match (out.last_mut(), piece) {
                (Some(Piece::Data(last)), Piece::Data(more)) => last.extend(more),
                (_, piece) => out.push(piece),
            }
        }
        out
    }

    #[test]
    fn separates_markers_from_data_wherever_the_stream_is_split() {
        assert_eq!(parse_all([STREAM]), expected());
        for at in 1..STREAM.len() {
            assert_eq!(parse_all([&STREAM[..at], &STREAM[at..]]), expected());
        }
        assert_eq!(parse_all(STREAM.chunks(1)), expected());
    }

    #[test]
    fn passes_other_sequences_and_malformed_markers_through() {
        for other in [
            &b"\x1b]0;title\x07\x1b[31mred\x1b[0m\x1b]777;notify;Hi;there\x07"[..],
            b"\x1b]777;rb-done;abc;x\x07\x1b]777;rb-start\x07",
        ] {
            assert_eq!(parse_all([other]), vec![data(other)]);
        }
    }

    #[test]
    fn holds_back_a_lone_escape_until_the_next_chunk() {
        let mut parser = MarkerParser::default();
        assert_eq!(parser.push(b"text\x1b"), vec![data(b"text")]);
        assert_eq!(parser.push(b"[0m"), vec![data(b"\x1b[0m")]);
    }

    #[test]
    fn another_programs_osc_777_never_swallows_a_marker() {
        let notify = b"\x1b]777;notify;hi\x1b\\";
        assert_eq!(
            parse_all([&[&notify[..], DONE].concat()[..]]),
            vec![data(notify), done()]
        );
        assert_eq!(
            parse_all([&b"\x1b]777;cut"[..], DONE]),
            vec![data(b"\x1b]777;cut"), done()]
        );
    }

    #[test]
    fn returns_held_back_text_on_flush() {
        let mut parser = MarkerParser::default();
        assert_eq!(parser.push(b"end\x1b]77"), vec![data(b"end")]);
        assert_eq!(parser.flush(), b"\x1b]77");
        assert_eq!(parser.flush(), b"");
    }

    #[test]
    fn gives_up_on_an_unterminated_sequence_too_long_to_be_a_marker() {
        let long = [&b"\x1b]777;"[..], &[b'x'; 200]].concat();
        assert_eq!(parse_all([&long[..]]), vec![data(&long)]);
    }
}
