/// The low bits of a `seq` count the events of 1 daemon. The bits above them are its draw.
const COUNT_BITS: u32 = 32;
const COUNT_MASK: u64 = (1 << COUNT_BITS) - 1;

/// The `seq` before the first one of a daemon. A daemon draws its high bits, so a cursor names the daemon that gave
/// it: a `seq` of another daemon, such as the one before a restart, has no place in the ring of this one.
#[derive(Clone, Copy, Default)]
pub(crate) struct SeqBase(u64);

impl SeqBase {
    /// 20 drawn bits keep a `seq` below 2^53, the last integer that each JSON reader holds exactly. No draw is 0,
    /// the base of a ring that nobody drew for.
    pub(crate) fn drawn() -> Self {
        Self::of_draw(rand::random_range(1..1 << 20))
    }

    pub(crate) fn of_draw(draw: u32) -> Self {
        Self(u64::from(draw) << COUNT_BITS)
    }

    pub(crate) fn before_first(self) -> u64 {
        self.0
    }

    /// The last `seq` of this daemon: the number after it is the first one of another draw.
    pub(crate) fn last(self) -> u64 {
        self.0 | COUNT_MASK
    }

    /// Whether `cursor` is a cursor of this daemon.
    pub(crate) fn gave(self, cursor: u64) -> bool {
        cursor >> COUNT_BITS == self.0 >> COUNT_BITS
    }

    /// `cursor` as a cursor of this daemon: one that another daemon gave has read nothing here.
    pub(crate) fn own(self, cursor: u64) -> u64 {
        if self.gave(cursor) { cursor } else { self.0 }
    }
}
