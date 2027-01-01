//! Tests of the node [`Arena`](super::arena::Arena). Nodes point to each other
//! by index. A removed node is not freed until the arena is dropped.

#[cfg(test)]
mod tests {
    use crate::tui::arena::Arena;
    use crate::tui::tag::Tag;

    #[test]
    fn append_builds_order_front_to_back() {
        let mut arena = Arena::new();
        let parent = arena.create(Tag::Div);
        let first = arena.create(Tag::Div);
        let second = arena.create(Tag::Div);
        let third = arena.create(Tag::Div);
        arena.append(parent, first);
        arena.append(parent, second);
        arena.append(parent, third);
        let kids_1: Vec<_> = arena.children(parent).collect();
        assert_eq!(
            kids_1,
            vec![first, second, third],
            "appended children stay in front-to-back order"
        );
        assert_eq!(
            arena.get(parent).child_count,
            3,
            "the parent counts three children after appends"
        );
    }

    #[test]
    fn insert_before_splices_into_the_middle() {
        let mut arena = Arena::new();
        let parent = arena.create(Tag::Div);
        let first = arena.create(Tag::Div);
        let second = arena.create(Tag::Div);
        let third = arena.create(Tag::Div);
        arena.append(parent, first);
        arena.append(parent, third);
        arena.insert_before(parent, second, Some(third));
        let kids_1: Vec<_> = arena.children(parent).collect();
        assert_eq!(
            kids_1,
            vec![first, second, third],
            "insert before splices a child into the middle"
        );
    }

    #[test]
    fn detach_removes_from_the_middle_and_relinks_neighbors() {
        let mut arena = Arena::new();
        let parent = arena.create(Tag::Div);
        let first = arena.create(Tag::Div);
        let second = arena.create(Tag::Div);
        let third = arena.create(Tag::Div);
        arena.append(parent, first);
        arena.append(parent, second);
        arena.append(parent, third);
        arena.detach(second);
        let kids_1: Vec<_> = arena.children(parent).collect();
        assert_eq!(
            kids_1,
            vec![first, third],
            "detach removes a child from the middle"
        );
        assert_eq!(
            arena.get(parent).child_count,
            2,
            "the parent counts two children after the detach"
        );
        assert_eq!(
            arena.get(second).parent,
            None,
            "a detached child has no parent"
        );
    }

    #[test]
    fn insert_before_doubles_as_a_move() {
        let mut arena = Arena::new();
        let parent = arena.create(Tag::Div);
        let first = arena.create(Tag::Div);
        let second = arena.create(Tag::Div);
        arena.append(parent, first);
        arena.append(parent, second);
        // Move `a` to the end.
        arena.insert_before(parent, first, None);
        let kids_1: Vec<_> = arena.children(parent).collect();
        assert_eq!(
            kids_1,
            vec![second, first],
            "insert before a child moves it"
        );
    }

    #[test]
    fn before_self_is_a_no_op() {
        let mut arena = Arena::new();
        let parent = arena.create(Tag::Div);
        let first = arena.create(Tag::Div);
        let second = arena.create(Tag::Div);
        arena.append(parent, first);
        arena.append(parent, second);
        arena.insert_before(parent, first, Some(first));
        let kids_1: Vec<_> = arena.children(parent).collect();
        assert_eq!(
            kids_1,
            vec![first, second],
            "insert before itself changes nothing"
        );
    }

    #[test]
    fn a_freed_subtree_leaves_its_slots_for_the_next_nodes() {
        let mut arena = Arena::new();
        let parent = arena.create(Tag::Div);
        let child = arena.create(Tag::Div);
        let grandchild = arena.create(Tag::Text);
        arena.append(parent, child);
        arena.append(child, grandchild);
        arena.free_children(parent);
        assert_eq!(
            arena.children(parent).count(),
            0,
            "a freed child must not be painted"
        );
        assert_eq!(
            arena.get(parent).child_count,
            0,
            "layout sizes its lists by the count"
        );
        let again = [arena.create(Tag::Text), arena.create(Tag::Text)];
        assert_eq!(
            again,
            [child, grandchild],
            "the grandchild was freed with its parent"
        );
        assert_eq!(arena.nodes.len(), 3, "a long run must not grow");
        assert!(
            arena.get(child).first_child.is_none(),
            "a reused slot must not bring old links"
        );
    }
}
