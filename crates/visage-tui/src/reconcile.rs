//! Patches a [`Host`] tree to match a new [`View`], and reuses nodes where the
//! shape matches. A nested component is its own [`Instance`]: it renders again
//! only when a signal that it read changes (see [`patch_dirty`]), not when an
//! ancestor renders.
//!
//! Siblings are matched by position, not by key: a reordered list mounts again
//! instead of moving. That is correct, and slower than it could be.

use std::collections::HashSet;
use std::hash::BuildHasher;

use crate::component::{ComponentBox, Instance};
use crate::component_mount::ComponentMount;
use crate::host::Host;
use crate::mounted::Mounted;
use crate::subscriber_id::SubscriberId;
use crate::view::{ComponentView, View};

/// The host node a `Mounted` subtree actually starts at — for `Component`,
/// its child's, recursively, since a component is transparent.
pub(crate) fn node_of<Handle: Copy>(mounted: &Mounted<Handle>) -> Handle {
    match mounted {
        Mounted::Text(node, _, _)
        | Mounted::Div(node, _, _)
        | Mounted::Wires(node, _)
        | Mounted::Hole(node) => *node,
        Mounted::Component(mount) => node_of(&mount.child),
    }
}

/// Mounts `view` fresh under `parent`, immediately before `before`.
pub fn mount<Backend: Host>(
    host: &mut Backend,
    parent: Backend::Node,
    before: Option<Backend::Node>,
    view: View,
) -> Mounted<Backend::Node> {
    match view {
        View::Text(props, text) => {
            let node = host.create_text(&props, &text);
            host.insert(parent, node, before);
            Mounted::Text(node, props, text)
        }
        View::Div(props, children) => {
            let node = host.create_div(&props);
            host.insert(parent, node, before);
            let mounted_children = children
                .into_iter()
                .map(|child| mount(host, node, None, child))
                .collect();
            Mounted::Div(node, props, mounted_children)
        }
        View::Wires(wires) => {
            let node = host.create_wires(&wires);
            host.insert(parent, node, before);
            Mounted::Wires(node, wires)
        }
        View::Hole => {
            let node = host.create_hole();
            host.insert(parent, node, before);
            Mounted::Hole(node)
        }
        View::Component(comp) => mount_component(host, parent, before, comp),
    }
}

/// Constructs and mounts a nested component from an owned [`ComponentView`]
/// — the one path that actually calls its builder.
pub(crate) fn mount_component<Backend: Host>(
    host: &mut Backend,
    parent: Backend::Node,
    before: Option<Backend::Node>,
    comp: ComponentView,
) -> Mounted<Backend::Node> {
    let ComponentView { type_key, build } = comp;
    let mut instance = Instance::new(build());
    let id = instance.subscriber_id();
    let view = instance.mount().unwrap_or(View::Hole);
    let child = Box::new(mount(host, parent, before, view));
    Mounted::Component(ComponentMount {
        id,
        type_key,
        instance,
        child,
    })
}

/// Mounts the tree's root component directly, with no
/// parent to ever compare identity against — unlike a nested
/// [`ComponentView`] (built via [`View::component`]), the root is never
/// re-mounted-vs-reused by a `patch` call, so it needs no `type_key` and
/// no props-capturing builder indirection.
///
/// [`View::component`]: crate::view::View::component
///
/// # Panics
///
/// If the root component finishes instead of producing a step on its very
/// first render — every real component loops forever, so this would indicate
/// a broken component, not a normal outcome.
pub fn mount_root<Backend: Host>(
    host: &mut Backend,
    root: Backend::Node,
    component: ComponentBox,
) -> Mounted<Backend::Node> {
    let mut instance = Instance::new(component);
    let id = instance.subscriber_id();
    let view = instance
        .mount()
        .expect("the root component must produce a view on mount");
    let child = Box::new(mount(host, root, None, view));
    Mounted::Component(ComponentMount {
        id,
        type_key: 0,
        instance,
        child,
    })
}

/// Tears down a mounted subtree. For a `Component`, dropping its
/// `Instance` (via `ComponentMount`'s own field, once this whole value is
/// dropped) is what approximates `gen.return()`'s cleanup role — see
/// `component.rs`'s module doc.
pub fn unmount<Backend: Host>(host: &mut Backend, mounted: &Mounted<Backend::Node>) {
    match mounted {
        Mounted::Component(mount) => unmount(host, &mount.child),
        Mounted::Text(..) | Mounted::Div(..) | Mounted::Wires(..) | Mounted::Hole(_) => {
            host.remove(node_of(mounted));
        }
    }
}

/// Patches `old` to match `view`, reusing its node(s) when the shape
/// (variant, and for `Component` the component identity — see
/// [`View::component`](crate::view::View::component)) matches, replacing
/// otherwise. For a `Component` that *is* reused, the new `ComponentView`'s
/// builder is simply dropped unused: reuse means keeping the already-
/// running instance and its own state exactly as it was, not feeding it
/// anything from this render. New data gets in through a signal.
pub fn patch<Backend: Host>(
    host: &mut Backend,
    parent: Backend::Node,
    old: Mounted<Backend::Node>,
    view: View,
) -> Mounted<Backend::Node> {
    match (old, view) {
        (Mounted::Text(node, prev_props, prev_text), View::Text(next_props, next_text)) => {
            if prev_props != next_props || prev_text != next_text {
                host.set_text(node, &next_props, &next_text);
            }
            Mounted::Text(node, next_props, next_text)
        }
        (Mounted::Div(node, prev_props, prev_children), View::Div(next_props, next_children)) => {
            if prev_props != next_props {
                host.set_div_props(node, &next_props);
            }
            let children = patch_children(host, node, prev_children, next_children);
            Mounted::Div(node, next_props, children)
        }
        (Mounted::Wires(node, old_wires), View::Wires(wires)) => {
            if old_wires != wires {
                host.set_wires(node, &wires);
            }
            Mounted::Wires(node, wires)
        }
        (Mounted::Hole(node), View::Hole) => Mounted::Hole(node),
        (Mounted::Component(old_comp), View::Component(new_comp))
            if old_comp.type_key == new_comp.type_key =>
        {
            // Same slot, same component: keep the running instance as-is.
            Mounted::Component(old_comp)
        }
        (old, view) => {
            // Shape (or component identity) changed: replace in place —
            // mount the new node right before whatever used to follow the
            // old one, then remove it.
            let before = host.next_sibling(node_of(&old));
            unmount(host, &old);
            mount(host, parent, before, view)
        }
    }
}

pub(crate) fn patch_children<Backend: Host>(
    host: &mut Backend,
    parent: Backend::Node,
    old_children: Vec<Mounted<Backend::Node>>,
    new_children: Vec<View>,
) -> Vec<Mounted<Backend::Node>> {
    let mut old_iter = old_children.into_iter();
    let mut result = Vec::with_capacity(new_children.len());
    for view in new_children {
        match old_iter.next() {
            Some(old_child) => result.push(patch(host, parent, old_child, view)),
            None => result.push(mount(host, parent, None, view)),
        }
    }
    for leftover in old_iter {
        unmount(host, &leftover);
    }
    result
}

/// Walks the whole mounted tree once, re-rendering and re-patching only
/// the components whose id is in `dirty` — the rest of the tree, and any
/// component not in `dirty`, is left completely untouched. This is what
/// makes children "yield independently": a leaf component's own signal
/// write re-renders *only* that component, never an ancestor.
///
/// A full tree walk every call rather than a cursor straight to the dirty
/// node(s) — simpler, and for a terminal UI the walk itself costs
/// nothing next to the render/paint/diff work already happening every
/// tick. `dirty` membership is what keeps the *work* (calling `render()`)
/// proportional to what actually changed, which is the property that
/// matters.
pub fn patch_dirty<Backend: Host, S: BuildHasher>(
    host: &mut Backend,
    parent: Backend::Node,
    mounted: Mounted<Backend::Node>,
    dirty: &HashSet<SubscriberId, S>,
) -> Mounted<Backend::Node> {
    match mounted {
        Mounted::Component(mut comp) => {
            if dirty.contains(&comp.id)
                && let Some(view) = comp.instance.render()
            {
                let old_child = *comp.child;
                // `patch` already handles every case a re-rendered
                // instance's new view can present against its previous
                // child: same shape (including a nested Component whose
                // identity matches) reuses in place, anything else mounts
                // fresh and unmounts the old one.
                comp.child = Box::new(patch(host, parent, old_child, view));
            }
            // Recurse regardless of whether *this* component just
            // rendered — a nested descendant can be dirty independent of
            // its ancestors. A component never changes which host node
            // its content lives under, so `parent` (not some node of the
            // component's own) is still the right parent for its child.
            let old_child = *comp.child;
            comp.child = Box::new(patch_dirty(host, parent, old_child, dirty));
            Mounted::Component(comp)
        }
        Mounted::Div(node, props, children) => {
            let children = children
                .into_iter()
                .map(|child| patch_dirty(host, node, child, dirty))
                .collect();
            Mounted::Div(node, props, children)
        }
        other @ (Mounted::Text(..) | Mounted::Wires(..) | Mounted::Hole(..)) => other, // no nested instances to walk into
    }
}

#[cfg(test)]
mod tests {
    use super::{Mounted, mount, patch};
    use crate::tui::tag::Tag;
    use crate::tui::tui_host::TuiHost;
    use crate::view::{DivProps, View};

    #[test]
    fn mounting_a_text_view_creates_one_text_node() {
        let mut host = TuiHost::new();
        let root = host.create_root();
        let mounted = mount(&mut host, root, None, View::text("hi"));
        assert_eq!(
            host.arena.children(root).count(),
            1,
            "mounting a text view creates exactly its host node"
        );
        let _ = mounted;
    }

    #[test]
    fn patching_the_same_shape_reuses_the_node_and_updates_content() {
        let mut host = TuiHost::new();
        let root = host.create_root();
        let mounted = mount(&mut host, root, None, View::text("first"));
        let before_ids: Vec<_> = host.arena.children(root).collect();

        let mounted = patch(&mut host, root, mounted, View::text("second"));
        let after_ids: Vec<_> = host.arena.children(root).collect();

        assert_eq!(
            before_ids, after_ids,
            "patching the same shape reuses the node, so no allocation"
        ); // same node reused
        let text_node = after_ids[0];
        assert_eq!(
            host.arena.get(text_node).text.as_deref(),
            Some("second"),
            "the reused node has the new words"
        );
        let _ = mounted;
    }

    #[test]
    fn patching_a_different_shape_replaces_the_node() {
        let mut host = TuiHost::new();
        let root = host.create_root();
        let mounted = mount(&mut host, root, None, View::text("hi"));
        let text_node = host
            .arena
            .children(root)
            .next()
            .expect("the mounted root has a text child");

        let mounted = patch(
            &mut host,
            root,
            mounted,
            View::div(DivProps::default(), vec![]),
        );
        let box_node = host
            .arena
            .children(root)
            .next()
            .expect("the mounted root has a box child");

        assert_eq!(
            host.arena.get(box_node).tag,
            Tag::Div,
            "a text node cannot become a box, so it is replaced"
        );
        assert_eq!(
            box_node, text_node,
            "else each change of shape would leak a slot"
        );
        let _ = mounted;
    }

    #[test]
    fn a_shorter_child_list_unmounts_the_tail() {
        let mut host = TuiHost::new();
        let root = host.create_root();
        let view = View::div(
            DivProps::default(),
            vec![View::text("a"), View::text("b"), View::text("c")],
        );
        let mounted = mount(&mut host, root, None, view);

        let view2 = View::div(DivProps::default(), vec![View::text("a")]);
        let mounted = patch(&mut host, root, mounted, view2);

        let Mounted::Div(box_node, _, _) = &mounted else {
            panic!("expected a box");
        };
        assert_eq!(
            host.arena.children(*box_node).count(),
            1,
            "the tail of a shorter list is freed"
        );
    }

    /// A view whose shape differs from that of the round before.
    fn shape(round: u32) -> View {
        if round.is_multiple_of(7) {
            return View::text("none");
        }
        let rows = (0..round % 5).map(|_| row(round.is_multiple_of(2)));
        View::div(DivProps::default(), rows.collect())
    }

    fn row(is_box: bool) -> View {
        if is_box {
            View::div(DivProps::default(), vec![View::text("cell")])
        } else {
            View::text("row")
        }
    }

    #[test]
    fn many_changes_of_shape_leave_the_arena_bounded() {
        let mut host = TuiHost::new();
        let root = host.create_root();
        let mut mounted = mount(&mut host, root, None, View::Hole);
        for round in 0..1000 {
            mounted = patch(&mut host, root, mounted, shape(round));
        }
        // The root, the box, and 4 rows of a box and a text each.
        let slots = host.arena.nodes.len();
        assert!(slots <= 10, "the arena grew to {slots} with the rounds");
        let _ = mounted;
    }

    #[test]
    fn a_longer_child_list_mounts_the_extra_tail() {
        let mut host = TuiHost::new();
        let root = host.create_root();
        let view = View::div(DivProps::default(), vec![View::text("a")]);
        let mounted = mount(&mut host, root, None, view);

        let view2 = View::div(DivProps::default(), vec![View::text("a"), View::text("b")]);
        let mounted = patch(&mut host, root, mounted, view2);

        let Mounted::Div(box_node, _, _) = &mounted else {
            panic!("expected a box");
        };
        assert_eq!(
            host.arena.children(*box_node).count(),
            2,
            "only the extra tail is new"
        );
    }

    #[test]
    fn a_nested_component_can_appear_as_a_boxs_child() {
        // Not a full Instance-isolation test (that lives in `runtime.rs`,
        // which has a real reactive loop to drive) — just confirms
        // `mount`/`patch` don't hit the old borrowed-`View` split's
        // unreachable panic when a Component sits inside a Box's children.
        use crate::component::{ComponentBox, Step};

        fn child() -> ComponentBox {
            Box::pin(
                #[coroutine]
                static || yield Step::View(View::text("child")),
            )
        }

        let mut host = TuiHost::new();
        let root = host.create_root();
        let view = View::div(DivProps::default(), vec![View::component(|()| child(), ())]);
        let mounted = mount(&mut host, root, None, view);
        let Mounted::Div(box_node, _, _) = &mounted else {
            panic!("expected a box");
        };
        assert_eq!(
            host.arena.children(*box_node).count(),
            1,
            "the box keeps one child"
        );
    }
}
