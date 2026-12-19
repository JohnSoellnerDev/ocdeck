use proptest::prelude::*;

use super::*;

fn chunked(body: &[u8]) -> Vec<u8> {
    let mut raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    raw.extend_from_slice(body);
    raw
}

/// A chunk size in hex, also at the edges of what fits in a number, and hex that doesn't fit.
fn chunk_size() -> impl Strategy<Value = String> {
    prop_oneof![
        (0..64usize).prop_map(|n| format!("{n:x}")),
        ((usize::MAX - 4)..=usize::MAX).prop_map(|n| format!("{n:x}")),
        any::<usize>().prop_map(|n| format!("{n:x}")),
        "[0-9a-fA-F]{1,20}",
    ]
}

proptest! {
    #![proptest_config(crate::strategies::config("proptest-regressions/http.txt"))]

    /// Anything that listens on the port can answer. Reading the answer never panics.
    #[test]
    fn any_answer_can_be_read(raw in any::<Vec<u8>>(), size in chunk_size(), rest in any::<Vec<u8>>()) {
        let _ = parse_response(&raw);
        let _ = parse_response(&chunked(&[size.as_bytes(), b"\r\n", &rest].concat()));
    }

    /// A body sent in pieces reads back as the whole body.
    #[test]
    fn pieces_join_to_the_body(pieces in prop::collection::vec("[ -~]{1,30}", 0..5)) {
        let mut body = Vec::new();
        for piece in &pieces {
            body.extend_from_slice(format!("{:x}\r\n{piece}\r\n", piece.len()).as_bytes());
        }
        body.extend_from_slice(b"0\r\n\r\n");
        prop_assert_eq!(parse_response(&chunked(&body)), Ok((200, pieces.concat())));
    }
}
