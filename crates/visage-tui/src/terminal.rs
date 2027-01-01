//! Shows a component on the real terminal, full screen, until the input handler
//! stops it.

use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::ops::ControlFlow;
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture};
pub use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::terminal::{
    self, BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use crossterm::{execute, queue};
use signal_hook::consts::signal::{SIGHUP, SIGQUIT, SIGTERM};
use signal_hook::{SigId, flag, low_level};

use crate::component::ComponentBox;
use crate::runtime::{Runtime, render_frame};
use crate::signal::Signal;
use crate::tui::layout_state::LayoutState;

/// The time in which an animation moves by one cell.
const STEP: Duration = Duration::from_millis(120);

/// Columns and rows.
pub type Size = (i32, i32);

/// The longest wait for an event, so that a signal that asks to stop is seen.
const SIGNAL_LOOK: Duration = Duration::from_millis(200);

/// The terminal belongs to a [`Session`] now.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Raw mode, the alternate screen, and the mouse. `Drop` gives them back.
struct Session;

impl Session {
    fn start() -> io::Result<Self> {
        static HOOK: Once = Once::new();
        // With `panic = "abort"` no `Drop` runs, but the panic hook does. It also
        // must run before the message, or the alternate screen hides it.
        HOOK.call_once(|| {
            let next = panic::take_hook();
            panic::set_hook(Box::new(move |info| {
                restore();
                next(info);
            }));
        });
        ACTIVE.store(true, Ordering::SeqCst);
        let session = Self;
        terminal::enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture, Hide)?;
        Ok(session)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        restore();
    }
}

fn restore() {
    if ACTIVE.swap(false, Ordering::SeqCst) {
        // Nothing useful is left to do when the terminal is gone.
        let _ = execute!(
            io::stdout(),
            EndSynchronizedUpdate,
            Show,
            DisableMouseCapture,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

/// Notes a signal that asks the process to end, so that the screen ends as on a key and gives the
/// terminal back. Once the screen ended, the process ignores these signals.
struct Stop {
    asked: Arc<AtomicBool>,
    handlers: Vec<SigId>,
}

impl Stop {
    fn watch() -> io::Result<Self> {
        let mut stop = Self {
            asked: Arc::default(),
            handlers: Vec::new(),
        };
        for signal in [SIGTERM, SIGHUP, SIGQUIT] {
            let handler = flag::register(signal, Arc::clone(&stop.asked))?;
            stop.handlers.push(handler);
        }
        Ok(stop)
    }

    fn is_asked(&self) -> bool {
        self.asked.load(Ordering::SeqCst)
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        for handler in self.handlers.drain(..) {
            low_level::unregister(handler);
        }
    }
}

/// Whether a screen can show here: stdout is a terminal, and the keys come from stdin, or from
/// `/dev/tty` when stdin is a pipe.
///
/// # Errors
///
/// When there is no terminal for the screen or for the keys.
pub fn check() -> io::Result<()> {
    let has_keys = || {
        io::stdin().is_terminal()
            || File::options()
                .read(true)
                .write(true)
                .open("/dev/tty")
                .is_ok()
    };
    if io::stdout().is_terminal() && has_keys() {
        Ok(())
    } else {
        Err(io::Error::other(
            "the screen needs a terminal: as its stdout, and for its keys",
        ))
    }
}

/// The size, or 80x24 for a terminal that does not report one.
fn size() -> io::Result<Size> {
    let (width, height) = terminal::size()?;
    Ok(if width == 0 || height == 0 {
        (80, 24)
    } else {
        (i32::from(width), i32::from(height))
    })
}

/// Shows `component` until `on_event` breaks, or until SIGTERM, SIGHUP or SIGQUIT. `component` gets the size of the
/// terminal as a signal. `on_event` gets each event, and the size at that time.
///
/// # Errors
///
/// As [`check`], or on an I/O error of the terminal.
pub fn run(
    component: impl FnOnce(Signal<Size>) -> ComponentBox,
    on_event: impl FnMut(&Event, Size) -> ControlFlow<()>,
) -> io::Result<()> {
    show(component, on_event, None, || {})
}

/// As [`run`], and calls `on_tick` again and again, with the time `every` between two
/// calls. It is the place to read new data and to put it in a signal.
///
/// # Errors
///
/// As [`run`].
pub fn run_with_ticks(
    component: impl FnOnce(Signal<Size>) -> ComponentBox,
    on_event: impl FnMut(&Event, Size) -> ControlFlow<()>,
    every: Duration,
    on_tick: impl FnMut(),
) -> io::Result<()> {
    show(component, on_event, Some(every), on_tick)
}

fn show(
    component: impl FnOnce(Signal<Size>) -> ComponentBox,
    mut on_event: impl FnMut(&Event, Size) -> ControlFlow<()>,
    every: Option<Duration>,
    mut on_tick: impl FnMut(),
) -> io::Result<()> {
    check()?;
    let stop = Stop::watch()?;
    let _session = Session::start()?;
    let viewport = Signal::new(size()?);
    let mut runtime = Runtime::terminal(component(viewport.clone()));
    let mut layout = LayoutState::new();
    let mut shown = None;
    let start = Instant::now();
    let mut next_tick = every.map(|every| start + every);
    loop {
        let clock = i32::try_from(start.elapsed().as_millis() / STEP.as_millis()).unwrap_or(0);
        runtime.set_clock(clock);
        let (width, height) = viewport.peek();
        let (bytes, buffer) =
            render_frame(&mut runtime, &mut layout, shown.as_ref(), (width, height));
        let next_step = buffer
            .animated
            .then(|| start + STEP * (clock.unsigned_abs() + 1));
        shown = Some(buffer);
        if !bytes.is_empty() {
            let mut stdout = io::stdout().lock();
            queue!(stdout, BeginSynchronizedUpdate)?;
            stdout.write_all(bytes.as_bytes())?;
            execute!(stdout, EndSynchronizedUpdate)?;
        }
        while !runtime.tick() && viewport.peek() == (width, height) {
            if stop.is_asked() {
                return Ok(());
            }
            if let (Some(every), Some(at)) = (every, next_tick)
                && Instant::now() >= at
            {
                on_tick();
                next_tick = Some(Instant::now() + every);
                continue;
            }
            // With no animation in view and no ticks, this only looks for a signal.
            let look = Instant::now() + SIGNAL_LOOK;
            let wake = [next_step, next_tick].into_iter().flatten().min();
            let arrives = event_arrives_by(wake.map_or(look, |wake| wake.min(look)))?;
            if !arrives && next_step.is_some_and(|at| Instant::now() >= at) {
                break;
            }
            if arrives && take_ready_events(&viewport, &mut on_event)?.is_break() {
                return Ok(());
            }
        }
    }
}

/// Waits until `deadline` for an event.
fn event_arrives_by(deadline: Instant) -> io::Result<bool> {
    event::poll(deadline.saturating_duration_since(Instant::now()))
}

/// Takes every event that is ready before the next frame: a wheel sends many.
fn take_ready_events(
    viewport: &Signal<Size>,
    on_event: &mut impl FnMut(&Event, Size) -> ControlFlow<()>,
) -> io::Result<ControlFlow<()>> {
    loop {
        let event = event::read()?;
        if let Event::Resize(..) = event {
            viewport.set(size()?);
        }
        if on_event(&event, viewport.peek()).is_break() {
            return Ok(ControlFlow::Break(()));
        }
        if !event::poll(Duration::ZERO)? {
            return Ok(ControlFlow::Continue(()));
        }
    }
}
