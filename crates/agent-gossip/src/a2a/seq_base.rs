use std::time::{SystemTime, UNIX_EPOCH};

/// The `seq` before the first one of a run of the daemon: the wall clock at its start, in µs. A run gives fewer
/// events than µs go by, so each `seq` of a run is below the start of each later run, and a cursor names the run
/// that gave it. The number stays below 2^53, the last integer that each JSON reader holds exactly, until the year
/// 2255.
#[derive(Clone, Copy, Default)]
pub(crate) struct SeqBase(u64);

impl SeqBase {
    pub(crate) fn now() -> Self {
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Self::at(u64::try_from(since_epoch.as_micros()).unwrap_or_default())
    }

    pub(crate) fn at(start: u64) -> Self {
        Self(start)
    }

    pub(crate) fn before_first(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::SeqBase;

    #[test]
    fn a_run_of_now_starts_at_the_clock() {
        let clock = || {
            let since_epoch = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("the clock is past 1970");
            u64::try_from(since_epoch.as_micros()).expect("fits until the year 586912")
        };
        let before = clock();
        let start = SeqBase::now().before_first();
        assert!((before..=clock()).contains(&start), "{start}");
    }
}
