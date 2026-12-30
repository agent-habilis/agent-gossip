//! The component runtime. A component is a native Rust generator: a coroutine
//! that yields a [`Step`]. Code above the first `yield` is setup and runs once.
//! Local variables keep their values between renders, and `Drop` is cleanup.
//!
//! ```ignore
//! #![feature(coroutines)]
//! use visage_tui::{ComponentBox, Signal, Step, View};
//!
//! fn counter(count: Signal<i32>) -> ComponentBox {
//!     Box::pin(
//!         #[coroutine]
//!         static move || {
//!             loop {
//!                 yield Step::View(View::text(&format!("count is {}", count.get())));
//!             }
//!         },
//!     )
//! }
//! ```
//!
//! A component either yields every view itself (the **loop** shape), or yields
//! a render thunk once and parks (the **thunk** shape).
//!
//! There is no error boundary: a Rust coroutine has no `gen.throw()`.

use std::collections::HashSet;
use std::ops::{Coroutine, CoroutineState};
use std::pin::Pin;
use std::rc::Rc;
use std::{fmt, mem};

use crate::reactive;
use crate::signal_id::SignalId;
use crate::subscriber_id::SubscriberId;
use crate::view::View;

/// What a component yields.
pub enum Step {
    /// The **loop** shape: a plain view. The component stays in control; the
    /// next step produces the next view.
    View(View),
    /// The **thunk** shape: parks the component. Every subsequent render
    /// calls this closure directly — `step` is never called again unless the
    /// component is torn down and rebuilt.
    Thunk(Rc<dyn Fn() -> View>),
}

// Hand-written: `Rc<dyn Fn() -> View>` has no `Debug` impl to derive from.
impl fmt::Debug for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Step::View(view) => {
                let mut tuple = f.debug_tuple("View");
                tuple.field(view);
                tuple.finish()
            }
            Step::Thunk(_) => {
                let mut tuple = f.debug_tuple("Thunk");
                tuple.field(&"<closure>");
                tuple.finish()
            }
        }
    }
}

/// A component body. `static` coroutines are fine: it is pinned, so a borrow can
/// live across a `yield`. A component that returns is finished, and the runtime
/// does not render it again.
pub type ComponentBox = Pin<Box<dyn Coroutine<(), Yield = Step, Return = ()>>>;

/// One running component instance.
// `Debug` is hand-written below: `Rc<dyn Fn() -> View>` has no `Debug` to
// derive from.
pub struct Instance {
    id: SubscriberId,
    finished: bool,
    component: ComponentBox,
    thunk: Option<Rc<dyn Fn() -> View>>,
    deps: HashSet<SignalId>,
    deps_alt: HashSet<SignalId>,
}

impl Instance {
    /// Wraps a component. Does not render yet: [`Instance::mount`] gives the
    /// first view.
    #[must_use]
    pub fn new(component: ComponentBox) -> Self {
        Self {
            id: reactive::next_subscriber_id(),
            finished: false,
            component,
            thunk: None,
            deps: HashSet::new(),
            deps_alt: HashSet::new(),
        }
    }

    #[must_use]
    pub fn subscriber_id(&self) -> SubscriberId {
        self.id
    }

    /// First render.
    pub fn mount(&mut self) -> Option<View> {
        self.resume_sync()
    }

    /// Re-renders: calls the parked thunk directly if there is one, otherwise
    /// steps the component and classifies what it produces. `None` means the
    /// component finished — not expected of a well-behaved component (which
    /// loops forever), but not a panic either; the caller simply stops
    /// re-rendering it.
    pub fn render(&mut self) -> Option<View> {
        self.resume_sync()
    }

    fn resume_sync(&mut self) -> Option<View> {
        let mut window = mem::take(&mut self.deps_alt);
        window.clear();
        let previous = reactive::open_tracking(window);

        let thunk = self.thunk.clone();
        let view = if let Some(thunk) = thunk {
            Some(thunk())
        } else if self.finished {
            // To resume a finished coroutine is a panic.
            None
        } else {
            match self.component.as_mut().resume(()) {
                CoroutineState::Yielded(step) => Some(self.adopt(step)),
                CoroutineState::Complete(()) => None,
            }
        };

        let deps = reactive::close_tracking(previous);
        reactive::resubscribe(self.id, &self.deps, &deps);
        self.deps_alt = mem::replace(&mut self.deps, deps);

        if view.is_none() {
            self.finished = true;
            reactive::unsubscribe_all(self.id, &self.deps);
        }
        view
    }

    /// Classifies a freshly-produced step. Adopting a thunk clears the
    /// tracking window *first*: reads made above the thunk (setup, which runs
    /// exactly once) are not dependencies — rerunning setup would always
    /// reproduce the same view — only the thunk's own reads are.
    fn adopt(&mut self, step: Step) -> View {
        match step {
            Step::View(view) => {
                self.thunk = None;
                view
            }
            Step::Thunk(thunk) => {
                self.thunk = Some(Rc::clone(&thunk));
                reactive::clear_current_tracking();
                thunk()
            }
        }
    }
}

impl fmt::Debug for Instance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("Instance");
        debug
            .field("id", &self.id)
            .field("finished", &self.finished);
        debug
            .field("parked", &self.thunk.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::{ComponentBox, Instance, Step};
    use crate::signal::Signal;
    use crate::view::View;

    fn text(view: Option<View>) -> String {
        match view {
            Some(View::Text(_, value)) => value.to_string(),
            other => panic!("expected text, got {other:?}"),
        }
    }

    struct Cleanup(Rc<Cell<bool>>);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    fn counting(count: Signal<i32>, dropped: Rc<Cell<bool>>) -> ComponentBox {
        Box::pin(
            #[coroutine]
            static move || {
                let _cleanup = Cleanup(dropped);
                let mut renders = 0;
                loop {
                    renders += 1;
                    yield Step::View(View::text(&format!("{renders}: {}", count.get())));
                }
            },
        )
    }

    #[test]
    fn a_loop_component_keeps_its_locals_and_drops_them_with_the_instance() {
        let count = Signal::new(0);
        let dropped = Rc::new(Cell::new(false));
        let mut instance = Instance::new(counting(count.clone(), Rc::clone(&dropped)));
        assert_eq!(
            text(instance.mount()),
            "1: 0",
            "the first render starts the counter"
        );
        count.set(5);
        assert_eq!(
            text(instance.render()),
            "2: 5",
            "the local survives the yield"
        );
        assert!(!dropped.get(), "the instance still lives, so its locals do");
        drop(instance);
        assert!(dropped.get(), "dropping the instance drops its locals");
    }

    #[test]
    fn a_thunk_component_runs_its_setup_once() {
        let count = Signal::new(0);
        let setups = Rc::new(Cell::new(0));
        let (inner_count, inner_setups) = (count.clone(), Rc::clone(&setups));
        let mut instance = Instance::new(Box::pin(
            #[coroutine]
            static move || {
                inner_setups.set(inner_setups.get() + 1);
                yield Step::Thunk(Rc::new(move || {
                    View::text(&format!("count is {}", inner_count.get()))
                }));
            },
        ));
        assert_eq!(
            text(instance.mount()),
            "count is 0",
            "the setup runs before the first view"
        );
        count.set(1);
        assert_eq!(
            text(instance.render()),
            "count is 1",
            "a new render reads the signal again"
        );
        assert_eq!(setups.get(), 1, "the thunk is not set up again");
    }

    #[test]
    fn a_finished_component_can_be_rendered_again_without_a_panic() {
        let mut instance = Instance::new(Box::pin(
            #[coroutine]
            static || {
                yield Step::View(View::text("only"));
            },
        ));
        assert_eq!(
            text(instance.mount()),
            "only",
            "the only step is the first view"
        );
        assert!(
            instance.render().is_none(),
            "a finished component renders nothing"
        );
        assert!(
            instance.render().is_none(),
            "a finished component stays finished"
        );
    }
}
