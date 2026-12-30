use crate::cli::jsonc_scan::{
    ScanError, comment_end, opens_comment, skip_trivia, string_end, value_end,
};

/// Room for 1 comment or string with text on both sides. Each contract is proven for a text of this
/// length, and stands in for its function only in a proof with the same length.
const LEN: usize = 6;

/// Whether a caller can cut an item from the text at `start` and `end`: the item is not empty, it
/// ends inside the text, and it ends on no byte in the middle of a UTF-8 character.
pub(super) fn is_cut(bytes: &[u8], start: usize, end: Result<usize, ScanError>) -> bool {
    end.is_ok_and(|end| {
        start < end
            && end <= bytes.len()
            && (bytes[end - 1].is_ascii() || bytes.get(end).is_none_or(u8::is_ascii))
    })
}

#[kani::proof_for_contract(string_end)]
#[kani::unwind(8)]
fn a_string_ends_at_a_cut() {
    let bytes: [u8; LEN] = kani::any();
    let end = string_end(&bytes, kani::any());
    kani::cover!(end.is_err(), "an escape hides the last quote");
    kani::cover!(end == Ok(LEN), "the string is the rest of the text");
}

#[kani::proof_for_contract(comment_end)]
#[kani::unwind(8)]
fn a_comment_ends_at_a_cut() {
    let bytes: [u8; LEN] = kani::any();
    let end = comment_end(&bytes, kani::any());
    kani::cover!(end.is_err(), "a comment that does not end");
    kani::cover!(end == Ok(LEN), "the comment is the rest of the text");
}

/// The contracts of the 2 inner scans stand in for their loops here and in the next proof.
#[kani::proof]
#[kani::stub_verified(string_end)]
#[kani::stub_verified(comment_end)]
#[kani::unwind(8)]
fn a_value_ends_at_a_cut() {
    let bytes: [u8; LEN] = kani::any();
    let start: usize = kani::any();
    kani::assume(start < LEN);
    let end = value_end(&bytes, start);
    kani::cover!(end.is_ok() && bytes[start] == b'{', "an object that closes");
    kani::cover!(end.is_err(), "a value that does not end");
    assert!(
        end.is_err() || is_cut(&bytes, start, end),
        "the caller would cut outside the text, or read the same byte for ever"
    );
}

#[kani::proof]
#[kani::stub_verified(comment_end)]
#[kani::unwind(8)]
fn trivia_ends_at_the_next_token() {
    let bytes: [u8; LEN] = kani::any();
    let start: usize = kani::any();
    kani::assume(start <= LEN);
    let scan = skip_trivia(&bytes, start);
    let Ok(end) = scan else {
        return;
    };
    kani::cover!(end == LEN && start == 0, "nothing but trivia");
    kani::cover!(end == start, "no trivia");
    kani::cover!(
        end > start && opens_comment(&bytes, start),
        "a comment is skipped"
    );
    assert!(
        end == start || is_cut(&bytes, start, scan),
        "the next read would start outside the text"
    );
    assert!(
        bytes
            .get(end)
            .is_none_or(|byte| !byte.is_ascii_whitespace()),
        "the parser would take a blank for a token"
    );
    assert!(
        !opens_comment(&bytes, end),
        "the parser would take a comment for a token"
    );
}
