use crate::tui::arena::Arena;
use crate::tui::node_id::NodeId;
use crate::tui::tag::Tag;

const ROOT: NodeId = NodeId(0);

/// The links of the children agree in both directions and with the count.
fn assert_list(arena: &Arena, parent: NodeId, expected: u32) {
    let mut count = 0;
    let mut before = None;
    let mut child = arena.get(parent).first_child;
    while let Some(id) = child {
        let node = arena.get(id);
        assert_eq!(node.parent, Some(parent), "a child of another parent");
        assert_eq!(node.previous, before, "the way back differs");
        before = child;
        child = node.next;
        count += 1;
    }
    assert_eq!(arena.get(parent).last_child, before, "a wrong last child");
    assert_eq!(count, expected, "a child is lost or there 2 times");
    assert_eq!(arena.get(parent).child_count, expected, "a wrong count");
}

/// Any move of a child before any other one, or to the end, keeps the list whole, and so
/// does a detach after it.
#[kani::proof]
#[kani::unwind(5)]
fn a_move_and_a_detach_keep_the_list_whole() {
    let mut arena = Arena::new();
    arena.create(Tag::Div);
    for _ in 0..3 {
        let child = arena.create(Tag::Hole);
        arena.append(ROOT, child);
    }
    let any_child = || {
        let index: u32 = kani::any();
        kani::assume((1..=3).contains(&index));
        NodeId(index)
    };
    let child = any_child();
    let before = if kani::any() { Some(any_child()) } else { None };
    arena.insert_before(ROOT, child, before);
    kani::cover!(before == Some(child), "a move to its own place");
    kani::cover!(before.is_none(), "a move to the end");
    assert_list(&arena, ROOT, 3);
    if let Some(before) = before
        && before != child
    {
        assert_eq!(
            arena.get(child).next,
            Some(before),
            "insertion keeps the sibling chain"
        );
    }
    let gone = any_child();
    arena.detach(gone);
    assert_list(&arena, ROOT, 2);
    assert_eq!(arena.get(gone).parent, None, "still a child");
}
