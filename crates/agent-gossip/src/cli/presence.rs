/// How an installed piece compares with what this binary would install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Presence {
    Absent,
    Matches,
    Differs,
}
