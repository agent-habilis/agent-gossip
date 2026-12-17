use super::disabling_variable::disabling_variable;

/// True when an opt-out variable turns the update check off for this process.
pub(crate) fn update_check_disabled() -> bool {
    disabling_variable().is_some()
}
