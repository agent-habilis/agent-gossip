/// The variables that turn the update check off, in the order `doctor` names them.
const OPT_OUT_VARIABLES: [&str; 3] = ["AGENT_GOSSIP_NO_UPDATE_CHECK", "DO_NOT_TRACK", "CI"];

/// A value counts when it is non-empty after trimming and is not `0` or
/// `false`, so `CI=""` and `CI=false` still check.
pub(crate) fn is_truthy(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
}

/// The first opt-out variable that is set to a truthy value, read through
/// `read` so that a test never touches the process environment.
pub(super) fn disabling_variable_with(
    read: impl Fn(&str) -> Option<String>,
) -> Option<&'static str> {
    OPT_OUT_VARIABLES
        .into_iter()
        .find(|name| read(name).is_some_and(|value| is_truthy(&value)))
}

/// The first opt-out variable of this process that turns the check off.
pub(crate) fn disabling_variable() -> Option<&'static str> {
    disabling_variable_with(|name| std::env::var(name).ok())
}

#[cfg(test)]
mod tests {
    fn with(name: &'static str, value: &'static str) -> impl Fn(&str) -> Option<String> {
        move |asked| (asked == name).then(|| value.to_owned())
    }

    #[test]
    fn each_variable_turns_the_check_off_with_a_truthy_value() {
        for name in ["AGENT_GOSSIP_NO_UPDATE_CHECK", "DO_NOT_TRACK", "CI"] {
            for value in ["1", "true", "TRUE", " yes ", "anything"] {
                assert_eq!(
                    super::disabling_variable_with(with(name, value)),
                    Some(name),
                    "{name}={value:?} must disable the check"
                );
            }
        }
    }

    #[test]
    fn a_falsy_or_missing_value_leaves_the_check_on() {
        for name in ["AGENT_GOSSIP_NO_UPDATE_CHECK", "DO_NOT_TRACK", "CI"] {
            for value in ["0", "false", "FALSE", "False", "", "  "] {
                assert_eq!(
                    super::disabling_variable_with(with(name, value)),
                    None,
                    "{name}={value:?} must not disable the check"
                );
            }
        }
        assert_eq!(
            super::disabling_variable_with(|_| None),
            None,
            "with nothing set the check is on"
        );
    }

    #[test]
    fn the_first_variable_in_the_list_is_named() {
        let both = |name: &str| (name != "CI").then(|| "1".to_owned());
        assert_eq!(
            super::disabling_variable_with(both),
            Some("AGENT_GOSSIP_NO_UPDATE_CHECK"),
            "doctor names the first variable of the list"
        );
    }
}
