use crate::tunnel::answer_head;

/// The index after the first empty line, with a lone LF or with CR LF.
fn after_empty_line(bytes: &[u8], from: usize) -> Option<usize> {
    let mut index = from;
    while index + 1 < bytes.len() {
        if bytes[index] == b'\n' && bytes[index + 1] == b'\n' {
            return Some(index + 2);
        }
        let has_third = index + 2 < bytes.len();
        if has_third && bytes[index..index + 3] == [b'\n', b'\r', b'\n'] {
            return Some(index + 3);
        }
        index += 1;
    }
    None
}

/// The origin chooses these bytes. A missed end would let a break after it look like a clean end.
#[kani::proof]
#[kani::unwind(20)]
fn a_head_ends_at_its_first_empty_line() {
    let bytes: [u8; 6] = kani::any();
    let from: usize = kani::any();
    kani::assume(from <= bytes.len());
    let end = answer_head::end_of_head(&bytes, from);
    kani::cover!(end == Some(2), "the head is 1 empty line");
    kani::cover!(end.is_none(), "the head goes on");
    assert_eq!(
        end,
        after_empty_line(&bytes, from),
        "the head and the body would mix"
    );
}
