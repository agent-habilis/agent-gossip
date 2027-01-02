use std::fmt;
use std::rc::Rc;

use crate::component_mount::ComponentMount;
use crate::view::{DivProps, TextProps, Wire};

/// The host-tree shadow of a [`View`](crate::view::View), remembered so the next render knows
/// what shape (and, for `Component`, *which* instance) produced each
/// node — the minimum a non-keyed reconciler needs to decide "patch in
/// place" vs "replace".
pub enum Mounted<Handle> {
    Text(Handle, TextProps, Rc<str>),
    Div(Handle, DivProps, Vec<Mounted<Handle>>),
    Wires(Handle, Rc<[Wire]>),
    Hole(Handle),
    Component(ComponentMount<Handle>),
}

// Hand-written for the same reason as `ComponentMount`'s: no need to
// require `Handle: Debug` just for a trace.
impl<Handle> fmt::Debug for Mounted<Handle> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Mounted::Text(_, _, text) => f.debug_tuple("Text").field(text).finish(),
            Mounted::Div(_, props, children) => {
                let count = children.len();
                f.debug_tuple("Div").field(props).field(&count).finish()
            }
            Mounted::Wires(_, wires) => f.debug_tuple("Wires").field(&wires.len()).finish(),
            Mounted::Hole(_) => write!(f, "Hole"),
            Mounted::Component(mount) => {
                let mut tuple = f.debug_tuple("Component");
                tuple.field(mount).finish()
            }
        }
    }
}
