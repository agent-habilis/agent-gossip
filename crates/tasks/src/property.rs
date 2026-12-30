use crate::util::{Invocation, output};
use crate::{TaskOutcome, quick};

pub(crate) fn run() -> TaskOutcome {
    output::status("Running", "property-based tests (prop_)");
    needs_a_test(&tests(&["--list"]).read()?)?;
    tests(&[]).run()?;
    Ok(())
}

fn tests(libtest_args: &[&str]) -> Invocation {
    let cargo = Invocation::cargo(["test", "-p", "agent-gossip", "prop_", "--"]);
    cargo.args(libtest_args).quiet()
}

/// libtest passes when a filter matches nothing, which reads as a green run.
fn needs_a_test(listed: &str) -> TaskOutcome {
    if quick::lists_a_test(listed) {
        return Ok(());
    }
    Err("no test has `prop_` in its name".into())
}

#[cfg(test)]
mod tests {
    use super::{self as property};

    #[test]
    fn a_run_of_no_property_is_an_error() {
        assert!(
            property::needs_a_test("0 tests, 0 benchmarks\n").is_err(),
            "a renamed prefix would leave the task green"
        );
        assert!(
            property::needs_a_test("mod::prop_x: test\n").is_ok(),
            "1 property is enough"
        );
    }
}
