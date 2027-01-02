# Trap

* [A test run started with \& in a script ignores SIGINT](background-test-runs-ignore-sigint.md) - A script that starts tests with `command \&` makes its children inherit an ignored SIGINT, so a test that stops a node with SIGINT can hang.
